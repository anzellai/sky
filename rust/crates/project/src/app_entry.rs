//! Structural read of a `Std.App` entry.
//!
//! A `Std.App` entry describes its app as a value: `App.app { … }` followed by
//! builder steps (`|> App.withGuard guard`, `|> secured`, `App.withRoutes r
//! app`, …), and runs it with the dispatcher `App.run`. The build needs to know
//! three things about that value without type-checking the whole program:
//!
//! * where the dispatcher is called (under whatever qualifier `Std.App` is
//!   imported as, or bare through `exposing (run)`), so it can be rewritten to
//!   the target's concrete runner;
//! * the `init` / `update` / `view` / `subscriptions` fields of the app value
//!   that is ACTUALLY passed to `run` (not a second `App.app` elsewhere in the
//!   file);
//! * every builder step applied to that value, including steps applied inside a
//!   local helper function (`secured a = a |> App.withGuard guard`).
//!
//! This module reads the CST produced by the `syntax` crate and evaluates the
//! app expression symbolically: it follows local bindings and inlines local
//! helper functions and lambdas, flattening `|>`, `<|` and direct application.
//! Anything it cannot account for is an `Err` naming the construct. It never
//! guesses and never drops a step: the caller decides, per builder name, whether
//! a step is carried, ignorable for its target, or an error.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use syntax::ast::{self, AstNode, Expr};
use syntax::{SyntaxKind, SyntaxNode};

/// How `Std.App` is imported by the entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppImport {
    /// True when the entry has an `import Std.App …` line.
    pub imported: bool,
    /// The qualifier `Std.App` is reachable under: the `as` alias, else the
    /// last path segment `App` (unless another module's alias claims `App`).
    /// Defaults to `App` when there is no import (source fragments).
    pub qualifier: Option<String>,
    /// Names exposed bare by the import (`exposing (run, withGuard)`).
    pub bare: HashSet<String>,
    /// `exposing (..)`.
    pub expose_all: bool,
}

impl AppImport {
    /// True when `name` is reachable bare (unqualified) from `Std.App`.
    pub fn is_bare(&self, name: &str) -> bool {
        self.imported && (self.expose_all || self.bare.contains(name))
    }

    /// True when the dotted module path `module` names `Std.App` in this file.
    pub fn is_qualifier(&self, module: &str) -> bool {
        module == "Std.App" || self.qualifier.as_deref() == Some(module)
    }

    /// The qualifier to write a generated reference with.
    pub fn qualifier_or_default(&self) -> String {
        self.qualifier.clone().unwrap_or_else(|| "App".to_string())
    }
}

fn parse(src: &str) -> ast::SourceFile {
    syntax::parse(src, base::FileId(0)).tree()
}

/// The syntax tree of a module's source, for the build's static scans.
pub(crate) fn parse_source(src: &str) -> ast::SourceFile {
    parse(src)
}

/// Read how `Std.App` is imported (see [`AppImport`]).
pub fn app_import(src: &str) -> AppImport {
    let file = parse(src);
    let mut claims: HashMap<String, String> = HashMap::new();
    for imp in file.imports() {
        if let (Some(alias), Some(path)) = (imp.alias(), imp.name()) {
            claims.insert(alias.text().to_string(), path.text());
        }
    }
    for imp in file.imports() {
        let Some(path) = imp.name().map(|n| n.text()) else {
            continue;
        };
        if path != "Std.App" {
            continue;
        }
        let alias = imp.alias().map(|a| a.text().to_string());
        let qualifier = match alias {
            Some(a) => Some(a),
            None => match claims.get("App") {
                Some(other) if other != "Std.App" => None,
                _ => Some("App".to_string()),
            },
        };
        let mut bare = HashSet::new();
        let mut expose_all = false;
        if let Some(exp) = imp.exposing() {
            let text = exp.syntax().text().to_string();
            let inner = text
                .trim()
                .trim_start_matches("exposing")
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .trim()
                .to_string();
            if inner == ".." {
                expose_all = true;
            } else {
                for item in inner.split(',') {
                    let name: String = item
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        bare.insert(name);
                    }
                }
            }
        }
        return AppImport {
            imported: true,
            qualifier,
            bare,
            expose_all,
        };
    }
    AppImport {
        imported: false,
        qualifier: Some("App".to_string()),
        bare: HashSet::new(),
        expose_all: false,
    }
}

/// Byte ranges of the module header and every import statement — references in
/// them (`exposing (run)`) are declarations, not calls.
fn header_ranges(src: &str) -> Vec<(usize, usize)> {
    let file = parse(src);
    let mut out = Vec::new();
    if let Some(h) = file.module_header() {
        let r = h.syntax().text_range();
        out.push((usize::from(r.start()), usize::from(r.end())));
    }
    for imp in file.imports() {
        let r = imp.syntax().text_range();
        out.push((usize::from(r.start()), usize::from(r.end())));
    }
    out
}

/// A reference to the bare `run` dispatcher in `src`: its byte span and, for a
/// qualified reference, the module qualifier as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRef {
    pub start: usize,
    pub end: usize,
    pub qualifier: Option<String>,
}

/// Every reference to the `Std.App` dispatcher `run` in `src` — `App.run`,
/// `A.run` under `import Std.App as A`, or bare `run` under `exposing (run)`.
/// The concrete runners (`App.runTui`, …) are different identifiers and never
/// match. Token-based, so comments and string literals never match, and it
/// works on source fragments with parse errors.
pub fn run_refs(src: &str) -> Vec<RunRef> {
    dispatcher_refs(src, "run")
}

/// Every reference to the `Std.App` function `name` in `src` (qualified under
/// whatever `Std.App` is imported as, or bare through `exposing`). Token-based
/// like [`run_refs`], so comments and string literals never match.
pub fn dispatcher_refs(src: &str, name: &str) -> Vec<RunRef> {
    let imp = app_import(src);
    let toks: Vec<syntax::LexToken> = syntax::lex(src);
    let skip = header_ranges(src);
    let in_header = |pos: usize| skip.iter().any(|(s, e)| pos >= *s && pos < *e);
    let text = |t: &syntax::LexToken| &src[t.start as usize..t.end as usize];
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let is_ident = matches!(t.kind, SyntaxKind::UpperIdent | SyntaxKind::LowerIdent);
        if !is_ident {
            i += 1;
            continue;
        }
        // Gather the maximal dotted chain of ADJACENT idents starting here.
        let mut parts: Vec<usize> = vec![i];
        let mut j = i;
        while j + 2 < toks.len()
            && toks[j + 1].kind == SyntaxKind::Dot
            && toks[j + 1].start == toks[j].end
            && matches!(
                toks[j + 2].kind,
                SyntaxKind::UpperIdent | SyntaxKind::LowerIdent
            )
            && toks[j + 2].start == toks[j + 1].end
            && toks[j].kind == SyntaxKind::UpperIdent
        {
            parts.push(j + 2);
            j += 2;
        }
        let preceded_by_dot =
            i > 0 && toks[i - 1].kind == SyntaxKind::Dot && toks[i - 1].end == t.start;
        let start = t.start as usize;
        let last = &toks[*parts.last().unwrap()];
        if !preceded_by_dot && !in_header(start) {
            if parts.len() >= 2 {
                let module = parts[..parts.len() - 1]
                    .iter()
                    .map(|k| text(&toks[*k]))
                    .collect::<Vec<_>>()
                    .join(".");
                if text(last) == name
                    && last.kind == SyntaxKind::LowerIdent
                    && imp.is_qualifier(&module)
                {
                    out.push(RunRef {
                        start,
                        end: last.end as usize,
                        qualifier: Some(module),
                    });
                }
            } else if t.kind == SyntaxKind::LowerIdent
                && text(t) == name
                && imp.is_bare(name)
                && !(i + 1 < toks.len()
                    && toks[i + 1].kind == SyntaxKind::Dot
                    && toks[i + 1].start == t.end)
            {
                out.push(RunRef {
                    start,
                    end: t.end as usize,
                    qualifier: None,
                });
            }
        }
        i = parts.last().unwrap() + 1;
    }
    out
}

/// True when `src` calls the `Std.App` dispatcher `run` (see [`run_refs`]).
pub fn uses_run(src: &str) -> bool {
    !run_refs(src).is_empty()
}

/// True when `src` calls `Std.App.serve`, which always starts a Sky.Live
/// server (see [`dispatcher_refs`]).
pub fn uses_serve(src: &str) -> bool {
    !dispatcher_refs(src, "serve").is_empty()
}

/// Rewrite every dispatcher reference to the concrete runner `runner`
/// (`runLive`, `runTui`, …), keeping the qualifier it was written with. A bare
/// `run` becomes `<qualifier>.<runner>`.
pub fn rewrite_run(src: &str, runner: &str) -> String {
    let imp = app_import(src);
    let refs = run_refs(src);
    let mut out = String::with_capacity(src.len() + 16);
    let mut at = 0;
    for r in refs {
        out.push_str(&src[at..r.start]);
        let q = r.qualifier.unwrap_or_else(|| imp.qualifier_or_default());
        out.push_str(&format!("{q}.{runner}"));
        at = r.end;
    }
    out.push_str(&src[at..]);
    out
}

// ---- the app value ---------------------------------------------------------

/// The verbatim source of an expression the build carries into generated code,
/// with the 0-based column its first line starts at (so a multi-line argument
/// can be re-indented without changing its layout).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgText {
    pub text: String,
    pub col: usize,
}

impl ArgText {
    pub fn is_multiline(&self) -> bool {
        self.text.contains('\n')
    }

    /// True when the text is a plain (possibly qualified) name.
    pub fn is_name(&self) -> bool {
        let t = self.text.trim();
        !t.is_empty()
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            && t.chars()
                .next()
                .map(|c| c.is_ascii_alphabetic())
                .unwrap_or(false)
    }

    /// True when the whole text is one parenthesised group (`()`, `(a b)`), so
    /// it needs no further parentheses to stand as a single argument.
    pub fn is_parenthesised(&self) -> bool {
        let t = self.text.trim();
        if !(t.starts_with('(') && t.ends_with(')')) {
            return false;
        }
        let mut depth = 0i32;
        let (mut in_str, mut escaped) = (false, false);
        for (i, c) in t.char_indices() {
            if in_str {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_str = false;
                }
                continue;
            }
            match c {
                '"' => in_str = true,
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 && i + 1 != t.len() {
                        return false;
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// The text on ONE line: each line's `--` comment dropped, lines joined by a
    /// space. Only safe for layout-free expressions (a route list).
    pub fn flat(&self) -> String {
        self.text
            .lines()
            .map(|l| strip_line_comment(l.trim()).trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A top-level binding `name =` whose body is this text, re-indented so the
    /// relative columns of every line are preserved (a `case` / `let` inside a
    /// multi-line lambda keeps its layout).
    pub fn render_binding(&self, name: &str) -> String {
        let lines: Vec<&str> = self.text.lines().collect();
        let indent = |l: &str| l.len() - l.trim_start().len();
        let min_cont = lines
            .iter()
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .map(|l| indent(l))
            .min()
            .unwrap_or(self.col);
        let base = self.col.min(min_cont);
        let mut out = format!(
            "{name} =\n{}{}\n",
            " ".repeat(4 + self.col - base),
            lines.first().copied().unwrap_or("").trim_start()
        );
        for l in lines.iter().skip(1) {
            if l.trim().is_empty() {
                out.push('\n');
            } else {
                out.push_str(&" ".repeat(4 + indent(l) - base));
                out.push_str(l.trim_start());
                out.push('\n');
            }
        }
        out
    }
}

/// The top-level definition a Sky.Spa client build needs for an `App.app`
/// field (`init`, `update`, `subscriptions`) under its canonical name.
///
/// The split's generated backend and frontend call these by name (`init ()`,
/// `update msg model`), so the synthesised entry must define them at top level
/// whatever the App record held (v0.27.0: an inline `init = \_ -> …` gave a
/// backend that called an undefined `init`). `value` is the field as the
/// synthesis writes it: a name (a top-level definition of `src` or of
/// `hoisted`, or an imported name), or a parenthesised one-line expression.
///
/// * `value` is already `canonical` → `Ok(None)`;
/// * a lambda (inline, or a binding whose value is a lambda) becomes a function
///   `canonical p1 … pn = body`, the body's layout kept, so the split reads its
///   `case msg of` and its model expression as if the user had written it;
/// * a top-level function of the entry is copied under `canonical` (its type
///   annotation too);
/// * any other expression becomes `canonical a0 … = (value) a0 …` with the
///   field's arity.
///
/// `Err` when the module already defines a DIFFERENT top-level `canonical`: the
/// client build cannot give the app's field that name.
pub fn canonical_config_binding(
    src: &str,
    hoisted: &str,
    value: &str,
    canonical: &str,
    arity: usize,
) -> Result<Option<String>, String> {
    let v = value.trim();
    let bare = v.trim_start_matches('(').trim_end_matches(')').trim();
    if v == canonical || bare == canonical {
        return Ok(None);
    }
    // `\msg model -> update msg model` is the canonical function itself.
    if let Some(copy) = copy_definition_as(
        &format!("spaCanonical_ =\n    {v}\n"),
        "spaCanonical_",
        canonical,
    ) {
        let words: Vec<&str> = copy.split_whitespace().collect();
        if let Some(eq) = words.iter().position(|w| *w == "=") {
            let (params, body) = (&words[1..eq], &words[eq + 1..]);
            if !params.is_empty()
                && body.len() == params.len() + 1
                && body[0] == canonical
                && body[1..] == *params
            {
                return Ok(None);
            }
        }
    }
    let file = parse(src);
    if file
        .decls()
        .any(|d| decl_name_of(&d).as_deref() == Some(canonical))
    {
        return Err(format!(
            "the `App.app` field `{canonical}` is `{v}`, and this module also defines a \
             different top-level `{canonical}`. A client (Sky.Spa) build needs the app's \
             `{canonical}` under that name: rename the other `{canonical}`, or pass it \
             as the field"
        ));
    }
    let is_name = !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && v.chars().next().is_some_and(|c| c.is_ascii_lowercase());
    if is_name && !v.contains('.') {
        for defs in [src, hoisted] {
            if let Some(copy) = copy_definition_as(defs, v, canonical) {
                return Ok(Some(copy));
            }
        }
    }
    if !is_name {
        let tmp = format!("spaCanonical_ =\n    {v}\n");
        if let Some(copy) = copy_definition_as(&tmp, "spaCanonical_", canonical) {
            return Ok(Some(copy));
        }
    }
    let args: Vec<String> = (0..arity).map(|i| format!("spaA{i}_")).collect();
    Ok(Some(format!(
        "{canonical} {a} =\n    ({v}) {a}\n",
        a = args.join(" ")
    )))
}

fn decl_name_of(d: &ast::Decl) -> Option<String> {
    match d {
        ast::Decl::Value(v) => v.name().map(|t| t.text().to_string()),
        ast::Decl::TypeAnno(a) => a.name().map(|t| t.text().to_string()),
        _ => None,
    }
}

/// The top-level definition `from` of `src` (with its type annotation),
/// renamed to `to`. A definition with no parameters whose body is a lambda
/// (`start = \_ -> …`) is written as a function (`to _ = …`). `None` when
/// `src` does not define `from`.
fn copy_definition_as(src: &str, from: &str, to: &str) -> Option<String> {
    let file = parse(src);
    let mut out = String::new();
    let mut found = false;
    for d in file.decls() {
        if decl_name_of(&d).as_deref() != Some(from) {
            continue;
        }
        match &d {
            ast::Decl::TypeAnno(a) => {
                let name = a.name()?;
                let start = usize::from(name.text_range().end());
                let end = usize::from(a.syntax().text_range().end());
                out.push_str(&format!("{to}{}\n", src[start..end].trim_end()));
            }
            ast::Decl::Value(v) => {
                found = true;
                let no_params = v.params().is_none_or(|pl| pl.params().next().is_none());
                let lambda = if no_params {
                    v.body().map(strip_parens).and_then(|b| match b {
                        Expr::Lambda(l) => Some(l),
                        _ => None,
                    })
                } else {
                    None
                };
                if let Some(l) = lambda {
                    let params: Vec<String> = l
                        .params()
                        .map(|pl| pl.params().map(|p| node_text(p.syntax())).collect())
                        .unwrap_or_default();
                    let body = l.body()?;
                    let off = content_start(body.syntax());
                    let line_start = src[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    let end = usize::from(body.syntax().text_range().end());
                    let arg = ArgText {
                        text: src[off..end].trim_end().to_string(),
                        col: off - line_start,
                    };
                    let head = if params.is_empty() {
                        to.to_string()
                    } else {
                        format!("{to} {}", params.join(" "))
                    };
                    out.push_str(&arg.render_binding(&head));
                } else if no_params {
                    // A value alias (`start = realStart`): a zero-parameter
                    // binding of a function value cannot be applied like a
                    // function in the generated code; the caller eta-expands.
                    return None;
                } else {
                    let name = v.name()?;
                    let start = usize::from(name.text_range().end());
                    let end = usize::from(v.syntax().text_range().end());
                    out.push_str(&format!("{to}{}\n", src[start..end].trim_end()));
                }
            }
            _ => {}
        }
    }
    found.then_some(out)
}

/// Truncate `s` at its first `--` that is not inside a `"…"` string literal.
fn strip_line_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let (mut in_str, mut escaped) = (false, false);
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            return &s[..i];
        } else if c == b'"' {
            in_str = true;
        }
        i += 1;
    }
    s
}

/// One builder step applied to the app value (`withGuard`, …) with its
/// arguments. `args` is empty when the caller did not ask for them (a step it
/// ignores for its target); `arity` is always the number written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStep {
    pub name: String,
    pub arity: usize,
    pub args: Vec<ArgText>,
}

/// The app value passed to `run`, read structurally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppValue {
    /// The `Std.App` constructor: `app`, `web`, `cli` or `tui`.
    pub builder: String,
    /// The constructor's record fields, in source order.
    pub fields: Vec<(String, ArgText)>,
    /// Builder steps in application order.
    pub steps: Vec<AppStep>,
    /// Zero-parameter top-level bindings the value flowed through
    /// (`appDef = App.app … |> …`). The caller may drop them from a derived
    /// entry that replaces `main`.
    pub value_bindings: Vec<String>,
    /// How `Std.App` is imported.
    pub import: AppImport,
}

/// A value bound in the symbolic environment.
#[derive(Clone)]
enum Bound {
    /// An expression, evaluated lazily in its own environment.
    Expr(Expr, Env),
    /// A function (a let-bound or lambda helper): params + body.
    Fn(Vec<Option<String>>, Expr, Env),
    /// The app value under construction.
    App(Box<Partial>),
    /// A local whose value the build cannot know (an enclosing lambda or
    /// `case` parameter): any use of it in carried code is an error.
    Opaque,
}

#[derive(Clone, Default)]
struct Env(Rc<HashMap<String, Bound>>);

impl Env {
    fn get(&self, name: &str) -> Option<&Bound> {
        self.0.get(name)
    }
    fn with(&self, binds: Vec<(String, Bound)>) -> Env {
        let mut m = (*self.0).clone();
        for (k, v) in binds {
            m.insert(k, v);
        }
        Env(Rc::new(m))
    }
}

#[derive(Clone)]
struct Partial {
    builder: String,
    fields: Vec<(String, ArgText)>,
    steps: Vec<AppStep>,
}

struct Reader<'a> {
    src: &'a str,
    imp: AppImport,
    decls: HashMap<String, ast::ValueDecl>,
    needs_args: &'a dyn Fn(&str) -> bool,
    value_bindings: Vec<String>,
    depth: usize,
}

const MAX_DEPTH: usize = 64;

/// Byte offset of the first non-trivia token of `n` (a node's range can start
/// at leading whitespace / comments the parser attached to it).
fn content_start(n: &SyntaxNode) -> usize {
    n.descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| !t.kind().is_trivia())
        .map(|t| usize::from(t.text_range().start()))
        .unwrap_or_else(|| usize::from(n.text_range().start()))
}

fn node_text(n: &SyntaxNode) -> String {
    n.text().to_string().trim().to_string()
}

fn strip_parens(e: Expr) -> Expr {
    let mut cur = e;
    while let Expr::Paren(p) = &cur {
        match p.syntax().children().find_map(Expr::cast) {
            Some(inner) => cur = inner,
            None => break,
        }
    }
    cur
}

/// The dotted text of a qualified reference without whitespace (`App.withGuard`).
fn qual_text(e: &Expr) -> String {
    e.syntax()
        .text()
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn split_qual(q: &str) -> (&str, &str) {
    match q.rsplit_once('.') {
        Some((m, n)) => (m, n),
        None => ("", q),
    }
}

fn pattern_names(params: Option<ast::ParamList>) -> Result<Vec<Option<String>>, String> {
    let mut out = Vec::new();
    if let Some(pl) = params {
        for p in pl.params() {
            match p {
                ast::Pattern::Var(v) => out.push(Some(node_text(v.syntax()))),
                ast::Pattern::Wildcard(_) => out.push(None),
                other => {
                    return Err(format!(
                        "the parameter `{}` is a pattern; the build reads only plain \
                         parameter names in a function applied to the App value",
                        node_text(other.syntax())
                    ))
                }
            }
        }
    }
    Ok(out)
}

impl<'a> Reader<'a> {
    fn col_of(&self, n: &SyntaxNode) -> usize {
        let off = content_start(n);
        let line_start = self.src[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
        off - line_start
    }

    fn enter(&mut self, what: &str) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(format!(
                "the App value is built through too many nested helpers (at `{what}`)"
            ));
        }
        Ok(())
    }

    /// The carried source text of `e`: follows a parameter / local that is
    /// bound to an expression, and rejects any other reference to a local the
    /// generated top-level code cannot see.
    fn arg_text(&mut self, e: &Expr, env: &Env, what: &str) -> Result<ArgText, String> {
        self.enter(what)?;
        let r = self.arg_text_inner(e, env, what);
        self.depth -= 1;
        r
    }

    fn arg_text_inner(&mut self, e: &Expr, env: &Env, what: &str) -> Result<ArgText, String> {
        let inner = strip_parens(e.clone());
        if let Expr::Ref(r) = &inner {
            let name = node_text(r.syntax());
            match env.get(&name) {
                Some(Bound::Expr(e2, env2)) => {
                    let (e2, env2) = (e2.clone(), env2.clone());
                    return self.arg_text(&e2, &env2, what);
                }
                Some(Bound::App(_)) => {
                    return Err(format!(
                        "the App value itself is passed as the `{what}` argument; the build \
                         cannot read that"
                    ))
                }
                Some(Bound::Fn(..)) => {
                    return Err(format!(
                        "the `{what}` argument `{name}` is a local function; move it to a \
                         top-level definition so the client build can reference it"
                    ))
                }
                Some(Bound::Opaque) | None => {}
            }
        }
        // Names bound INSIDE the argument (lambda params, let names, case
        // patterns) are its own; any other name must be top-level.
        let node = e.syntax();
        // Read from the syntax: a bind line `p <- e`, a record field
        // pattern `{ a }` and an alias `… as r` bind names too.
        let inside = crate::cst_names::names_bound_inside(node);
        for d in node.descendants() {
            if d.kind() != SyntaxKind::RefExpr {
                continue;
            }
            let name = node_text(&d);
            if inside.contains(&name) {
                continue;
            }
            if env.get(&name).is_some() {
                return Err(format!(
                    "the `{what}` argument `{}` uses `{name}`, a parameter or local binding of \
                     the code that builds the App value; the client build places this argument \
                     at top level, where `{name}` does not exist. Pass a top-level function \
                     (or name it with a top-level definition) instead",
                    one_line(&node_text(node))
                ));
            }
        }
        Ok(ArgText {
            text: node.text().to_string().trim().to_string(),
            col: self.col_of(node),
        })
    }

    fn decl(&self, name: &str) -> Option<ast::ValueDecl> {
        self.decls.get(name).cloned()
    }

    /// Evaluate `e` to the app value.
    fn eval(&mut self, e: &Expr, env: &Env) -> Result<Partial, String> {
        self.enter(&one_line(&node_text(e.syntax())))?;
        let r = self.eval_inner(e, env);
        self.depth -= 1;
        r
    }

    fn eval_inner(&mut self, e: &Expr, env: &Env) -> Result<Partial, String> {
        let e = strip_parens(e.clone());
        match &e {
            Expr::Ref(r) => {
                let name = node_text(r.syntax());
                match env.get(&name).cloned() {
                    Some(Bound::App(p)) => return Ok(*p),
                    Some(Bound::Expr(e2, env2)) => return self.eval(&e2, &env2),
                    Some(Bound::Fn(..)) => {
                        return Err(format!("`{name}` is a function, not an App value"))
                    }
                    Some(Bound::Opaque) => {
                        return Err(format!(
                            "`{name}` is a lambda or `case` parameter; the build cannot know \
                             which App value it holds"
                        ))
                    }
                    None => {}
                }
                let Some(d) = self.decl(&name) else {
                    return Err(format!(
                        "`{name}` is not an App value defined in this module; the build reads \
                         the App value from this file only"
                    ));
                };
                let params = pattern_names(d.params())?;
                if !params.is_empty() {
                    return Err(format!(
                        "`{name}` takes parameters, so it is not an App value by itself"
                    ));
                }
                let body = d.body().ok_or_else(|| format!("`{name}` has no body"))?;
                if !self.value_bindings.contains(&name) {
                    self.value_bindings.push(name.clone());
                }
                self.eval(&body, &Env::default())
            }
            Expr::Let(l) => {
                let env2 = self.bind_let(l, env)?;
                let body = l
                    .body()
                    .ok_or_else(|| "a `let` without an `in` body".to_string())?;
                self.eval(&body, &env2)
            }
            Expr::Bin(b) => {
                let op = b.op().map(|t| t.text().to_string()).unwrap_or_default();
                let (lhs, rhs) = match (b.lhs(), b.rhs()) {
                    (Some(l), Some(r)) => (l, r),
                    _ => return Err("an incomplete operator expression".to_string()),
                };
                match op.as_str() {
                    "|>" => {
                        let app = self.eval(&lhs, env)?;
                        self.apply(&rhs, env, Vec::new(), app)
                    }
                    "<|" => {
                        let app = self.eval(&rhs, env)?;
                        self.apply(&lhs, env, Vec::new(), app)
                    }
                    _ => Err(format!(
                        "the operator `{op}` in `{}` does not build an App value",
                        one_line(&node_text(e.syntax()))
                    )),
                }
            }
            Expr::Call(c) => {
                let parts = c.parts();
                if parts.len() < 2 {
                    return Err("an incomplete application".to_string());
                }
                let head = strip_parens(parts[0].clone());
                if let Some(builder) = self.constructor_name(&head) {
                    if parts.len() != 2 {
                        return Err(format!(
                            "`{}` takes exactly one record argument",
                            qual_text(&head)
                        ));
                    }
                    let fields = self.record_fields(&parts[1], env)?;
                    return Ok(Partial {
                        builder,
                        fields,
                        steps: Vec::new(),
                    });
                }
                // A local function applied to ALL its parameters: bind them and
                // read its body (`mkApp db`, `secured appDef`).
                if let Some((params, body, fenv, _)) = self.resolve_fn(&head, env)? {
                    if params.len() == parts.len() - 1 {
                        let binds = params
                            .iter()
                            .zip(parts[1..].iter())
                            .filter_map(|(p, a)| {
                                p.as_ref()
                                    .map(|p| (p.clone(), Bound::Expr(a.clone(), env.clone())))
                            })
                            .collect();
                        return self.eval(&body, &fenv.with(binds));
                    }
                }
                // `f a1 … an app`: the LAST argument is the App value.
                let last = parts.last().unwrap().clone();
                let app = self.eval(&last, env)?;
                let pre: Vec<(Expr, Env)> = parts[1..parts.len() - 1]
                    .iter()
                    .map(|p| (p.clone(), env.clone()))
                    .collect();
                self.apply(&parts[0], env, pre, app)
            }
            other => Err(format!(
                "the build cannot read `{}` as an App value; build it from `App.app {{ … }}` \
                 and builder steps (`|> App.with…`)",
                one_line(&node_text(other.syntax()))
            )),
        }
    }

    /// The parameters + body of `head` when it names a function defined in this
    /// module (a top-level function, a let-bound function, or a lambda).
    #[allow(clippy::type_complexity)]
    fn resolve_fn(
        &self,
        head: &Expr,
        env: &Env,
    ) -> Result<Option<(Vec<Option<String>>, Expr, Env, String)>, String> {
        match head {
            Expr::Ref(r) => {
                let name = node_text(r.syntax());
                match env.get(&name) {
                    Some(Bound::Fn(params, body, fenv)) => {
                        return Ok(Some((params.clone(), body.clone(), fenv.clone(), name)))
                    }
                    Some(_) => return Ok(None),
                    None => {}
                }
                match self.decl(&name) {
                    Some(d) => {
                        let params = pattern_names(d.params())?;
                        if params.is_empty() {
                            return Ok(None);
                        }
                        let body = d.body().ok_or_else(|| format!("`{name}` has no body"))?;
                        Ok(Some((params, body, Env::default(), name)))
                    }
                    None => Ok(None),
                }
            }
            Expr::Lambda(l) => {
                let params = pattern_names(l.params())?;
                let body = l
                    .body()
                    .ok_or_else(|| "a lambda without a body".to_string())?;
                Ok(Some((params, body, env.clone(), "a lambda".to_string())))
            }
            _ => Ok(None),
        }
    }

    /// `app` / `web` / `cli` / `tui` when `head` names a `Std.App` constructor.
    fn constructor_name(&self, head: &Expr) -> Option<String> {
        let name = match head {
            Expr::QualRef(_) => {
                let q = qual_text(head);
                let (m, n) = split_qual(&q);
                if !self.imp.is_qualifier(m) {
                    return None;
                }
                n.to_string()
            }
            Expr::Ref(r) => {
                let n = node_text(r.syntax());
                if !self.imp.is_bare(&n) {
                    return None;
                }
                n
            }
            _ => return None,
        };
        matches!(name.as_str(), "app" | "web" | "cli" | "tui").then_some(name)
    }

    fn record_fields(&mut self, e: &Expr, env: &Env) -> Result<Vec<(String, ArgText)>, String> {
        let inner = strip_parens(e.clone());
        match &inner {
            Expr::Record(r) => {
                let mut out = Vec::new();
                for f in r.fields() {
                    let name = f
                        .name()
                        .map(|t| t.text().to_string())
                        .ok_or_else(|| "a record field without a name".to_string())?;
                    let v = f
                        .value()
                        .ok_or_else(|| format!("the record field `{name}` has no value"))?;
                    let t = self.arg_text(&v, env, &name)?;
                    out.push((name, t));
                }
                Ok(out)
            }
            Expr::Ref(r) => {
                let name = node_text(r.syntax());
                if let Some(Bound::Expr(e2, env2)) = env.get(&name).cloned() {
                    return self.record_fields(&e2, &env2);
                }
                match self.decl(&name) {
                    Some(d) if d.params().map(|p| p.params().count()).unwrap_or(0) == 0 => {
                        let body = d.body().ok_or_else(|| format!("`{name}` has no body"))?;
                        self.record_fields(&body, &Env::default())
                    }
                    _ => Err(format!(
                        "the App record `{name}` is not a record defined in this module"
                    )),
                }
            }
            other => Err(format!(
                "the App constructor argument `{}` is not a record literal; write \
                 `App.app {{ init = …, update = …, view = …, subscriptions = … }}`",
                one_line(&node_text(other.syntax()))
            )),
        }
    }

    fn bind_let(&mut self, l: &ast::LetExpr, env: &Env) -> Result<Env, String> {
        let mut binds = Vec::new();
        for b in l.bindings() {
            let Some(name) = b.name().map(|t| t.text().to_string()) else {
                continue; // a destructuring binding: names it binds shadow nothing we read
            };
            let Some(body) = b.body() else {
                continue; // an annotation line
            };
            let params = pattern_names(b.syntax().children().find_map(ast::ParamList::cast))?;
            if params.is_empty() {
                binds.push((name, Bound::Expr(body, env.clone())));
            } else {
                binds.push((name, Bound::Fn(params, body, env.clone())));
            }
        }
        Ok(env.with(binds))
    }

    /// Apply the function expression `f` (with leading arguments `pre`) to the
    /// app value.
    fn apply(
        &mut self,
        f: &Expr,
        env: &Env,
        pre: Vec<(Expr, Env)>,
        app: Partial,
    ) -> Result<Partial, String> {
        self.enter(&one_line(&node_text(f.syntax())))?;
        let r = self.apply_inner(f, env, pre, app);
        self.depth -= 1;
        r
    }

    fn apply_inner(
        &mut self,
        f: &Expr,
        env: &Env,
        pre: Vec<(Expr, Env)>,
        app: Partial,
    ) -> Result<Partial, String> {
        let f = strip_parens(f.clone());
        match &f {
            Expr::Call(c) => {
                let parts = c.parts();
                let mut args: Vec<(Expr, Env)> = parts[1..]
                    .iter()
                    .map(|p| (p.clone(), env.clone()))
                    .collect();
                args.extend(pre);
                self.apply(&parts[0], env, args, app)
            }
            Expr::QualRef(_) => {
                let q = qual_text(&f);
                let (m, n) = split_qual(&q);
                if self.imp.is_qualifier(m) {
                    self.step(n, pre, app)
                } else {
                    Err(format!(
                        "`{q}` is applied to the App value, but it is defined in another module; \
                         the build cannot see what it does to the app. Apply the `App.with…` \
                         builders in this file (a local helper function is fine)"
                    ))
                }
            }
            Expr::Ref(r) => {
                let name = node_text(r.syntax());
                match env.get(&name).cloned() {
                    Some(Bound::Fn(params, body, fenv)) => {
                        return self.call_fn(&name, &params, &body, &fenv, pre, app)
                    }
                    Some(Bound::Expr(e2, env2)) => return self.apply(&e2, &env2, pre, app),
                    Some(Bound::App(_)) => {
                        return Err(format!(
                            "`{name}` holds the App value but is applied as a function"
                        ))
                    }
                    Some(Bound::Opaque) => {
                        return Err(format!(
                            "`{name}` is a lambda or `case` parameter applied to the App value; \
                             the build cannot see what it does to the app"
                        ))
                    }
                    None => {}
                }
                if self.imp.is_bare(&name) && self.decl(&name).is_none() {
                    return self.step(&name, pre, app);
                }
                let Some(d) = self.decl(&name) else {
                    return Err(format!(
                        "`{name}` is applied to the App value, but it is not a function defined \
                         in this module; the build cannot see what it does to the app"
                    ));
                };
                let params = pattern_names(d.params())?;
                let body = d.body().ok_or_else(|| format!("`{name}` has no body"))?;
                self.call_fn(&name, &params, &body, &Env::default(), pre, app)
            }
            Expr::Lambda(l) => {
                let params = pattern_names(l.params())?;
                let body = l
                    .body()
                    .ok_or_else(|| "a lambda without a body".to_string())?;
                self.call_fn("a lambda", &params, &body, env, pre, app)
            }
            other => Err(format!(
                "the build cannot read `{}`, which is applied to the App value; use \
                 `App.with…` builders or a local helper function",
                one_line(&node_text(other.syntax()))
            )),
        }
    }

    fn call_fn(
        &mut self,
        name: &str,
        params: &[Option<String>],
        body: &Expr,
        fenv: &Env,
        pre: Vec<(Expr, Env)>,
        app: Partial,
    ) -> Result<Partial, String> {
        let total = pre.len() + 1;
        if params.len() > total {
            return Err(format!(
                "`{name}` takes {} parameters but is applied to the App value with {} \
                 argument(s); the build reads only fully applied helpers",
                params.len(),
                total
            ));
        }
        let mut binds = Vec::new();
        let mut rest: Vec<(Expr, Env)> = Vec::new();
        let mut app_slot = Some(app);
        for (i, (e, env)) in pre.into_iter().enumerate() {
            match params.get(i) {
                Some(Some(p)) => binds.push((p.clone(), Bound::Expr(e, env))),
                Some(None) => {}
                None => rest.push((e, env)),
            }
        }
        if params.len() == total {
            let app = app_slot.take().unwrap();
            match &params[total - 1] {
                Some(p) => binds.push((p.clone(), Bound::App(Box::new(app)))),
                None => {
                    return Err(format!(
                        "`{name}` ignores the App value it is given (`_` parameter)"
                    ))
                }
            }
            let env2 = fenv.with(binds);
            self.eval(body, &env2)
        } else {
            let env2 = fenv.with(binds);
            self.apply(body, &env2, rest, app_slot.take().unwrap())
        }
    }

    fn step(
        &mut self,
        name: &str,
        pre: Vec<(Expr, Env)>,
        mut app: Partial,
    ) -> Result<Partial, String> {
        if !name.starts_with("with") {
            return Err(format!(
                "`App.{name}` is applied to the App value, but it is not an `App.with…` builder"
            ));
        }
        let arity = pre.len();
        let mut args = Vec::new();
        if (self.needs_args)(name) {
            for (e, env) in &pre {
                args.push(self.arg_text(e, env, name)?);
            }
        }
        app.steps.push(AppStep {
            name: name.to_string(),
            arity,
            args,
        });
        Ok(app)
    }
}

fn one_line(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 80 {
        let cut: String = flat.chars().take(77).collect();
        format!("{cut}...")
    } else {
        flat
    }
}

/// Read the app value passed to the `Std.App` dispatcher `run` in `src`.
///
/// `needs_args(builder)` says whether the caller will use a builder step's
/// arguments; the arguments of other steps are not read (so an ignored step
/// never fails on an argument the caller would not carry).
///
/// When `src` has no `run` call, the legacy form is read: a top-level `app`
/// binding.
pub fn read_app_value(src: &str, needs_args: &dyn Fn(&str) -> bool) -> Result<AppValue, String> {
    let file = parse(src);
    let imp = app_import(src);
    let mut decls: HashMap<String, ast::ValueDecl> = HashMap::new();
    for d in file.decls() {
        if let ast::Decl::Value(v) = d {
            if let Some(n) = v.name() {
                decls.entry(n.text().to_string()).or_insert(v);
            }
        }
    }
    let mut reader = Reader {
        src,
        imp: imp.clone(),
        decls,
        needs_args,
        value_bindings: Vec::new(),
        depth: 0,
    };
    let refs = run_refs(src);
    let q = imp.qualifier_or_default();
    let partial = if refs.len() > 1 {
        return Err(format!(
            "the entry calls `{q}.run` {} times; a `Std.App` entry runs exactly one app",
            refs.len()
        ));
    } else if let Some(r) = refs.first() {
        // The CST node of the reference, then its argument.
        let root = file.syntax().clone();
        let node = root
            .token_at_offset(syntax::TextSize::from(r.start as u32))
            .right_biased()
            .and_then(|t| {
                t.parent_ancestors()
                    .find(|n| matches!(n.kind(), SyntaxKind::QualRefExpr | SyntaxKind::RefExpr))
            })
            .ok_or_else(|| format!("`{q}.run` is not in an expression the build can read"))?;
        let mut cur = node.clone();
        while let Some(p) = cur.parent() {
            if p.kind() == SyntaxKind::ParenExpr {
                cur = p;
            } else {
                break;
            }
        }
        let parent = cur
            .parent()
            .ok_or_else(|| format!("`{q}.run` is not applied to an App value"))?;
        let arg: Expr = match parent.kind() {
            SyntaxKind::CallExpr => {
                let c = ast::CallExpr::cast(parent.clone()).unwrap();
                let parts = c.parts();
                if parts.first().map(|p| p.syntax() == &cur).unwrap_or(false) && parts.len() == 2 {
                    parts[1].clone()
                } else {
                    return Err(format!(
                        "`{q}.run` must be applied to exactly one App value"
                    ));
                }
            }
            SyntaxKind::BinExpr => {
                let b = ast::BinExpr::cast(parent.clone()).unwrap();
                let op = b.op().map(|t| t.text().to_string()).unwrap_or_default();
                match (op.as_str(), b.lhs(), b.rhs()) {
                    ("<|", Some(l), Some(rhs)) if l.syntax() == &cur => rhs,
                    ("|>", Some(lhs), Some(rr)) if rr.syntax() == &cur => lhs,
                    _ => return Err(format!("`{q}.run` must be applied to the App value")),
                }
            }
            _ => return Err(format!("`{q}.run` must be applied to the App value")),
        };
        // Locals in scope at the call: every enclosing `let` (read), and every
        // enclosing lambda / `case` parameter (opaque — carried code must not
        // use them), outermost first.
        let mut scopes: Vec<SyntaxNode> = node
            .ancestors()
            .filter(|n| {
                matches!(
                    n.kind(),
                    SyntaxKind::LetExpr | SyntaxKind::LambdaExpr | SyntaxKind::MatchArm
                )
            })
            .collect();
        scopes.reverse();
        let mut env = Env::default();
        for sc in &scopes {
            if let Some(l) = ast::LetExpr::cast(sc.clone()) {
                env = reader.bind_let(&l, &env)?;
            } else {
                let mut names = Vec::new();
                let pats: Vec<SyntaxNode> = if sc.kind() == SyntaxKind::LambdaExpr {
                    sc.children()
                        .filter(|c| c.kind() == SyntaxKind::ParamList)
                        .collect()
                } else {
                    ast::MatchArm::cast(sc.clone())
                        .and_then(|a| a.pattern())
                        .map(|p| vec![p.syntax().clone()])
                        .unwrap_or_default()
                };
                for p in pats {
                    for d in p.descendants() {
                        if d.kind() == SyntaxKind::PatVar {
                            names.push((node_text(&d), Bound::Opaque));
                        }
                    }
                }
                env = env.with(names);
            }
        }
        reader.eval(&arg, &env)?
    } else if reader.decls.contains_key("app") {
        let root_ref = syntax::parse("x = app\n", base::FileId(0))
            .tree()
            .decls()
            .find_map(|d| match d {
                ast::Decl::Value(v) => v.body(),
                _ => None,
            })
            .ok_or_else(|| "internal: could not build a reference to `app`".to_string())?;
        reader.eval(&root_ref, &Env::default())?
    } else {
        return Err(format!(
            "no `{q}.run <app>` call found; write `main = {q}.run app`"
        ));
    };
    Ok(AppValue {
        builder: partial.builder,
        fields: partial.fields,
        steps: partial.steps,
        value_bindings: reader.value_bindings,
        import: imp,
    })
}

// ---- the setup a Task-chained `main` runs before the app -------------------

/// How a `main` reaches `App.run app`, for a client (Sky.Spa) build that
/// drops `main` and generates the backend's own.
#[derive(Debug, Clone, Default)]
pub struct RunChain {
    /// The setup Task `main` runs before the app (see [`main_run_chain`]).
    pub setup: Option<ArgText>,
    /// Top-level bindings that exist only to run the app (`start = setup |>
    /// Task.andThen (\_ -> App.run app)` reached as `main = start`, or the
    /// named continuation `runIt _ = App.run app`). The build drops them with
    /// `main`: they reference the app value, which the client build moves.
    pub carriers: Vec<String>,
}

/// Every form of `main` a client (Sky.Spa) build carries, as the refusal
/// lists them (`main = <form>`). A test parses each one, so the list names
/// exactly the forms that carry (v0.29.2 seventh Judge: the prefix
/// `Task.andThen (\_ -> App.run app) setup` carried but was not listed).
pub const CARRIED_FORMS: &[&str] = &[
    "setup |> Task.andThen (\\_ -> App.run app)",
    "Task.andThen (\\_ -> App.run app) setup",
    "Task.andThen (\\_ -> App.run app) <| setup",
    "setup |> Task.andThen runIt   (with runIt _ = App.run app)",
    "start                         (with start = one of the forms above)",
    "let _ = setup in App.run app   (a failed setup does not stop the app)",
];

/// The setup Task a `main` runs BEFORE `App.run app` when it chains the two:
///
/// ```text
/// main = setup |> Task.andThen (\_ -> App.run app)
/// main = Task.andThen (\_ -> App.run app) setup
/// main = Task.andThen (\_ -> App.run app) <| setup
/// main = setup |> Task.andThen runIt        -- runIt _ = App.run app
/// main = start                              -- start = <one of the above>
/// ```
///
/// (each optionally under a `let … in` in `main`, whose bindings the caller
/// carries itself). A client (Sky.Spa) build drops `main` and generates the
/// backend's own, so a setup it did not carry would never run on the server.
///
/// `setup` is `None` when the body (after any `let`) IS the `App.run` call, or
/// when no `App.run` is reached from `main`. `Err` for any other expression
/// around `App.run` (a `case`, an `if`, `Task.map`), and for an `App.run`
/// reached any other way: the build cannot tell what runs before the app, and
/// it never drops it silently.
pub fn main_run_chain(src: &str) -> Result<RunChain, String> {
    let file = parse(src);
    let imp = app_import(src);
    let q = imp.qualifier_or_default();
    let mut decls: HashMap<String, ast::ValueDecl> = HashMap::new();
    for d in file.decls() {
        if let ast::Decl::Value(v) = d {
            if let Some(n) = v.name() {
                decls.entry(n.text().to_string()).or_insert(v);
            }
        }
    }
    let Some(main) = decls.get("main").cloned() else {
        return Ok(RunChain::default());
    };
    let refs = run_refs(src);
    let refused = || -> String {
        let forms: String = CARRIED_FORMS
            .iter()
            .map(|f| format!("\n    main = {}", f.replace("App.", &format!("{q}."))))
            .collect();
        format!(
            "`main` runs `{q}.run` inside an expression a client (Sky.Spa) build cannot \
             carry: the build generates the backend's own `main`, so the work `main` does \
             around the app would never run on the server. Run the setup first and the app \
             last, in one of these forms:{forms}"
        )
    };
    let mut carriers: Vec<String> = Vec::new();
    let setup = chain_in(
        &file,
        src,
        &q,
        &decls,
        &main,
        &refs,
        &mut carriers,
        true,
        &refused,
    )?;
    // Every `App.run` must sit in `main` or a carrier; a carrier must be used
    // by `main` (or another carrier) only, since the build drops it.
    let owner = |pos: usize| -> Option<String> {
        decls
            .iter()
            .find(|(_, v)| {
                let r = v.syntax().text_range();
                usize::from(r.start()) <= pos && pos < usize::from(r.end())
            })
            .map(|(n, _)| n.clone())
    };
    for r in &refs {
        match owner(r.start) {
            Some(n) if n == "main" || carriers.contains(&n) => {}
            Some(_) => return Err(refused()),
            None => {}
        }
    }
    for c in &carriers {
        for (n, v) in &decls {
            if n == "main" || carriers.contains(n) {
                continue;
            }
            if references_ident(&v.syntax().text().to_string(), c) {
                return Err(format!(
                    "`{c}` runs `{q}.run`, and `{n}` uses it too. A client (Sky.Spa) build \
                     drops `main` and the bindings that only run the app, so `{n}` would \
                     reference a name that is gone. Use `{c}` from `main` only."
                ));
            }
        }
    }
    Ok(RunChain {
        setup: match setup {
            Some(e) => {
                let off = content_start(e.syntax());
                let end = usize::from(e.syntax().text_range().end());
                let line_start = src[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
                Some(ArgText {
                    text: src[off..end].trim_end().to_string(),
                    col: off - line_start,
                })
            }
            None => None,
        },
        carriers,
    })
}

/// [`main_run_chain`]'s setup alone.
/// The boot-setup `let` prefix of the app's `main`, read from the syntax:
///
/// ```text
/// main =
///     let
///         _ = Task.run (System.loadEnv ())
///         _ <- Data.ensureSchema
///     in
///     App.run app
/// ```
///
/// The client (Sky.Spa) build drops `main` and generates the backend's own, so
/// it carries these lines into the backend's setup Task. `block` is the lines
/// verbatim, the first one at its own column (also when it shares a line with
/// `let`), so the layout of every line stays as written. Bind lines (`p <-
/// e`, docs/design/let-bind-lines.md §6) are carried with the rest: in a
/// `Task` block they chain the setup in order. `names` are the names the
/// lines bind (`_` excluded). `None` when `main`'s body is not a `let`.
pub fn main_let_setup(src: &str) -> Option<MainLetSetup> {
    let file = parse(src);
    let main = file.decls().find_map(|d| match d {
        ast::Decl::Value(v) if v.name().is_some_and(|n| n.text() == "main") => Some(v),
        _ => None,
    })?;
    let Expr::Let(l) = strip_parens(main.body()?) else {
        return None;
    };
    let lines: Vec<SyntaxNode> = l
        .syntax()
        .children()
        .filter(|c| {
            matches!(
                c.kind(),
                SyntaxKind::LetBinding | SyntaxKind::DestructureBinding | SyntaxKind::BindBinding
            )
        })
        .collect();
    let significant = |n: &SyntaxNode, last: bool| {
        let mut toks = n
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|t| !t.kind().is_trivia());
        if last {
            toks.last()
        } else {
            toks.next()
        }
    };
    let start = usize::from(significant(lines.first()?, false)?.text_range().start());
    let end = usize::from(significant(lines.last()?, true)?.text_range().end());
    let line_start = src[..start].rfind('\n').map_or(0, |i| i + 1);
    let col = src[line_start..start].chars().count();
    let block = format!("{}{}", " ".repeat(col), src.get(start..end)?);
    let mut bound = HashSet::new();
    for line in &lines {
        crate::cst_names::let_line_names(line, false, &mut bound);
    }
    bound.remove("_");
    let mut names: Vec<String> = bound.into_iter().collect();
    names.sort();
    Some(MainLetSetup { block, names })
}

/// See [`main_let_setup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainLetSetup {
    /// The `let` lines of `main`, verbatim.
    pub block: String,
    /// The names the lines bind, sorted (`_` excluded).
    pub names: Vec<String>,
}

pub fn main_run_chain_setup(src: &str) -> Result<Option<ArgText>, String> {
    Ok(main_run_chain(src)?.setup)
}

/// The `App.run …` call inside `decl` (the reference, its parentheses, then
/// the application `App.run x`, `x |> App.run`, `App.run <| x`), parentheses
/// stripped. `None` when `decl` has no such call.
fn run_call_in(file: &ast::SourceFile, decl: &ast::ValueDecl, refs: &[RunRef]) -> Option<Expr> {
    let range = decl.syntax().text_range();
    let r = refs
        .iter()
        .find(|r| range.contains(syntax::TextSize::from(r.start as u32)))?;
    let root = file.syntax().clone();
    let node = root
        .token_at_offset(syntax::TextSize::from(r.start as u32))
        .right_biased()
        .and_then(|t| {
            t.parent_ancestors()
                .find(|n| matches!(n.kind(), SyntaxKind::QualRefExpr | SyntaxKind::RefExpr))
        })?;
    let mut cur = node;
    while let Some(p) = cur.parent() {
        if p.kind() == SyntaxKind::ParenExpr {
            cur = p;
        } else {
            break;
        }
    }
    let call = match cur.parent() {
        Some(p) if matches!(p.kind(), SyntaxKind::CallExpr | SyntaxKind::BinExpr) => p,
        _ => return None,
    };
    Expr::cast(call).map(strip_parens)
}

/// The setup `decl`'s body chains before the app (see [`main_run_chain`]).
/// `is_main` allows the `let … in` prefix the caller carries; a carrier
/// binding found on the way is pushed to `carriers`.
#[allow(clippy::too_many_arguments)]
fn chain_in(
    file: &ast::SourceFile,
    src: &str,
    q: &str,
    decls: &HashMap<String, ast::ValueDecl>,
    decl: &ast::ValueDecl,
    refs: &[RunRef],
    carriers: &mut Vec<String>,
    is_main: bool,
    refused: &dyn Fn() -> String,
) -> Result<Option<Expr>, String> {
    let _ = src;
    let Some(body) = decl.body() else {
        return Ok(None);
    };
    let mut body = strip_parens(body);
    if let Expr::Let(l) = &body {
        if !is_main {
            return Err(refused());
        }
        match l.body() {
            Some(b) => body = strip_parens(b),
            None => return Ok(None),
        }
    }
    let run_call = run_call_in(file, decl, refs);
    if let Some(rc) = &run_call {
        if body.syntax() == rc.syntax() {
            return Ok(None);
        }
    }
    // A zero-parameter top-level binding that runs the app: `main = start`.
    let top_ref = |e: &Expr| -> Option<(String, ast::ValueDecl)> {
        let Expr::Ref(_) = strip_parens(e.clone()) else {
            return None;
        };
        let name = qual_text(&strip_parens(e.clone()));
        let v = decls.get(&name)?;
        if name == "main" || carriers.contains(&name) {
            return None;
        }
        reaches_run(file, decls, refs, &name, &mut Vec::new()).then(|| (name, v.clone()))
    };
    if run_call.is_none() {
        if let Some((name, v)) = top_ref(&body) {
            if v.params().map(|p| p.params().count()).unwrap_or(0) == 0 {
                carriers.push(name);
                return chain_in(file, src, q, decls, &v, refs, carriers, false, refused);
            }
        }
    }
    // The `Sky.Core.Task` qualifiers in scope, and whether `andThen` is bare.
    let mut task_quals: Vec<String> = Vec::new();
    let mut bare_and_then = false;
    for i in file.imports() {
        if i.name().map(|n| n.text()).as_deref() != Some("Sky.Core.Task") {
            continue;
        }
        task_quals.push("Sky.Core.Task".to_string());
        if let Some(a) = i.alias() {
            task_quals.push(a.text().to_string());
        }
        if let Some(exp) = i.exposing() {
            let t = exp.syntax().text().to_string();
            if t.contains("..") || references_ident(&t, "andThen") {
                bare_and_then = true;
            }
        }
    }
    let is_and_then = |e: &Expr| -> bool {
        let t = qual_text(&strip_parens(e.clone()));
        match t.rsplit_once('.') {
            Some((m, n)) => n == "andThen" && task_quals.iter().any(|q| q == m),
            None => t == "andThen" && bare_and_then,
        }
    };
    // A one-parameter function whose body is the run call `call`, and whose
    // parameter (a `_`, `()` or unused name) the call does not use.
    let ignores_param = |params: Option<ast::ParamList>, call: &Expr| -> bool {
        let Some(pl) = params else {
            return false;
        };
        let params: Vec<ast::Pattern> = pl.params().collect();
        if params.len() != 1 {
            return false;
        }
        let run_text = call.syntax().text().to_string();
        params[0]
            .syntax()
            .descendants()
            .all(|d| d.kind() != SyntaxKind::PatVar || !references_ident(&run_text, &node_text(&d)))
    };
    // The continuation: `\_ -> App.run app` here, or a named top-level
    // `runIt _ = App.run app`. Returns the carrier name for the latter.
    let continuation = |e: &Expr| -> Option<Option<String>> {
        match strip_parens(e.clone()) {
            Expr::Lambda(l) => {
                let rc = run_call.as_ref()?;
                let b = l.body()?;
                (strip_parens(b).syntax() == rc.syntax() && ignores_param(l.params(), rc))
                    .then_some(None)
            }
            Expr::Ref(_) => {
                let name = qual_text(&strip_parens(e.clone()));
                if name == "main" || carriers.contains(&name) {
                    return None;
                }
                let v = decls.get(&name)?;
                let rc = run_call_in(file, v, refs)?;
                let b = strip_parens(v.body()?);
                (b.syntax() == rc.syntax() && ignores_param(v.params(), &rc)).then_some(Some(name))
            }
            _ => None,
        }
    };
    // `Task.andThen k`, as a partial application.
    let and_then_k = |e: &Expr| -> Option<Option<String>> {
        let Expr::Call(c) = strip_parens(e.clone()) else {
            return None;
        };
        let parts = c.parts();
        if parts.len() == 2 && is_and_then(&parts[0]) {
            continuation(&parts[1])
        } else {
            None
        }
    };
    let found: Option<(Expr, Option<String>)> = match &body {
        Expr::Bin(b) => {
            let op = b.op().map(|t| t.text().to_string()).unwrap_or_default();
            match (op.as_str(), b.lhs(), b.rhs()) {
                ("|>", Some(l), Some(rr)) => and_then_k(&rr).map(|k| (l, k)),
                ("<|", Some(l), Some(rr)) => and_then_k(&l).map(|k| (rr, k)),
                _ => None,
            }
        }
        Expr::Call(c) => {
            let parts = c.parts();
            if parts.len() == 3 && is_and_then(&parts[0]) {
                continuation(&parts[1]).map(|k| (parts[2].clone(), k))
            } else {
                None
            }
        }
        _ => None,
    };
    match found {
        Some((setup, carrier)) => {
            if let Some(c) = carrier {
                carriers.push(c);
            }
            Ok(Some(setup))
        }
        // `main` reaches no `App.run` at all: nothing to carry (the caller's
        // check of every `App.run` reference refuses one found elsewhere).
        None if run_call.is_none() => Ok(None),
        None => Err(refused()),
    }
}

/// True when the top-level binding `name` runs the app: its body holds the
/// `App.run` call, or names a top-level binding that does (`start = setup
/// |> Task.andThen runIt` with `runIt _ = App.run app`). `seen` stops a cycle.
fn reaches_run(
    file: &ast::SourceFile,
    decls: &HashMap<String, ast::ValueDecl>,
    refs: &[RunRef],
    name: &str,
    seen: &mut Vec<String>,
) -> bool {
    if seen.iter().any(|s| s == name) {
        return false;
    }
    seen.push(name.to_string());
    let Some(v) = decls.get(name) else {
        return false;
    };
    if run_call_in(file, v, refs).is_some() {
        return true;
    }
    let Some(body) = v.body() else {
        return false;
    };
    let text = body.syntax().text().to_string();
    let mut names: Vec<&String> = decls.keys().filter(|n| n.as_str() != "main").collect();
    names.sort();
    names
        .into_iter()
        .any(|n| references_ident(&text, n) && reaches_run(file, decls, refs, n, seen))
}

/// True when `ident` occurs in `hay` as a whole identifier.
fn references_ident(hay: &str, ident: &str) -> bool {
    let bytes = hay.as_bytes();
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut from = 0;
    while let Some(rel) = hay[from..].find(ident) {
        let at = from + rel;
        let after = at + ident.len();
        if (at == 0 || !is_id(bytes[at - 1])) && (after >= bytes.len() || !is_id(bytes[after])) {
            return true;
        }
        from = at + 1;
    }
    false
}

// ---- static builder arguments ---------------------------------------------

/// The value of the LAST `builder` step's single argument, evaluated
/// statically to a `String` (see [`static_string`]). `Ok(None)` when the app
/// value has no such step. Used for a builder whose value must be known at
/// BUILD time (`App.withAppUrl`: a phone cannot read the build machine's env).
///
/// The app value is read by [`read_app_value`], so a step applied through a
/// local helper (`pointAt u a = a |> App.withAppUrl u`) is followed and its
/// argument traced back to the call site.
pub fn builder_string_arg(src: &str, builder: &str) -> Result<Option<String>, String> {
    let value = read_app_value(src, &|n: &str| n == builder)?;
    let q = value.import.qualifier_or_default();
    let Some(step) = value.steps.iter().rev().find(|s| s.name == builder) else {
        return Ok(None);
    };
    if step.args.len() != 1 {
        return Err(format!(
            "`{q}.{builder}` is applied to {} argument(s) before the app; it takes one",
            step.arity
        ));
    }
    static_string(src, &step.args[0]).map(Some)
}

/// True when the app value carries a `builder` step that takes no argument
/// besides the app (`App.withBundledClient`), read like
/// [`builder_string_arg`]. A step applied to an argument is an `Err`.
pub fn has_builder(src: &str, builder: &str) -> Result<bool, String> {
    let value = read_app_value(src, &|_: &str| false)?;
    let q = value.import.qualifier_or_default();
    match value.steps.iter().rev().find(|s| s.name == builder) {
        None => Ok(false),
        Some(step) if step.arity == 0 => Ok(true),
        Some(step) => Err(format!(
            "`{q}.{builder}` takes no argument besides the app, but is applied to {}",
            step.arity
        )),
    }
}

/// Evaluate `arg` to a `String` without running the program: a string literal,
/// or a zero-parameter top-level binding in `src` whose body is (in turn) one of
/// these. Anything else is an `Err` saying why the build cannot know its value.
pub fn static_string(src: &str, arg: &ArgText) -> Result<String, String> {
    let file = parse(src);
    let mut decls: HashMap<String, ast::ValueDecl> = HashMap::new();
    for d in file.decls() {
        if let ast::Decl::Value(v) = d {
            if let Some(n) = v.name() {
                decls.entry(n.text().to_string()).or_insert(v);
            }
        }
    }
    let mut seen: Vec<String> = Vec::new();
    eval_static_string(arg.text.trim(), &decls, &mut seen)
}

fn eval_static_string(
    text: &str,
    decls: &HashMap<String, ast::ValueDecl>,
    seen: &mut Vec<String>,
) -> Result<String, String> {
    let mut t = text.trim().to_string();
    let parenthesised = |s: &str| {
        ArgText {
            text: s.to_string(),
            col: 0,
        }
        .is_parenthesised()
    };
    while t.len() >= 2 && parenthesised(&t) {
        t = t[1..t.len() - 1].trim().to_string();
    }
    if t.starts_with("\"\"\"") {
        return Err(format!(
            "`{}` is a triple-quoted string; use a plain \"…\" string literal",
            one_line(&t)
        ));
    }
    if t.starts_with('"') {
        return parse_string_literal(&t).ok_or_else(|| {
            format!(
                "`{}` is computed at run time; the build reads only a single string literal",
                one_line(&t)
            )
        });
    }
    let is_ident = t
        .chars()
        .next()
        .map(|c| c.is_ascii_lowercase() || c == '_')
        .unwrap_or(false)
        && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if is_ident {
        if seen.iter().any(|s| s == &t) {
            return Err(format!("`{t}` is defined in terms of itself"));
        }
        let Some(d) = decls.get(&t) else {
            return Err(format!(
                "`{t}` is not a top-level definition in this module, so its value is only \
                 known at run time"
            ));
        };
        if d.params().map(|p| p.params().count()).unwrap_or(0) > 0 {
            return Err(format!(
                "`{t}` is a function, so its result is only known at run time"
            ));
        }
        let body = d
            .body()
            .ok_or_else(|| format!("`{t}` has no body"))?
            .syntax()
            .text()
            .to_string();
        seen.push(t.clone());
        let r = eval_static_string(&body, decls, seen);
        seen.pop();
        return r;
    }
    let is_qualified = t.contains('.')
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if is_qualified {
        return Err(format!(
            "`{t}` is defined in another module; the build reads a string literal or a \
             top-level String constant in the entry module"
        ));
    }
    Err(format!(
        "`{}` is computed at run time; the build reads only a string literal or a \
         top-level String constant",
        one_line(&t)
    ))
}

/// Decode one `"…"` Sky string literal that spans the WHOLE of `t`. `None`
/// when `t` is not exactly one literal (`"a" ++ "b"`, trailing text).
fn parse_string_literal(t: &str) -> Option<String> {
    let mut chars = t.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    loop {
        let c = chars.next()?;
        match c {
            '"' => break,
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '\\' => out.push('\\'),
                'u' => {
                    if chars.next()? != '{' {
                        return None;
                    }
                    let mut hex = String::new();
                    loop {
                        let h = chars.next()?;
                        if h == '}' {
                            break;
                        }
                        hex.push(h);
                    }
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            },
            '\n' => return None,
            c => out.push(c),
        }
    }
    if chars.as_str().trim().is_empty() {
        Some(out)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "module Main exposing (main)\n\nimport Std.App as App\n\n\n";

    fn all(_: &str) -> bool {
        true
    }

    /// `main = let … in App.run app`: the lines come from the syntax, bind lines
    /// included, with their layout and the names they bind
    /// (docs/design/let-bind-lines.md §6). The text scan this replaces missed a
    /// bind line's name (no `=`) and a block that starts on the `let` line.
    #[test]
    fn main_let_setup_reads_bind_lines_from_the_syntax() {
        let src = format!(
            "{HEAD}main =\n    let\n        _ <- Data.ensureSchema\n        -- seed it\n        ( n, m ) <- Data.counts\n        total =\n            n\n                + m\n    in\n    App.run appDef\n"
        );
        let s = main_let_setup(&src).unwrap();
        assert_eq!(
            s.block,
            "        _ <- Data.ensureSchema\n        -- seed it\n        ( n, m ) <- Data.counts\n        total =\n            n\n                + m"
        );
        assert_eq!(s.names, ["m", "n", "total"]);

        let one_line = format!("{HEAD}main =\n    let cfg <- Data.load in App.run appDef\n");
        let s = main_let_setup(&one_line).unwrap();
        assert_eq!(s.block, "        cfg <- Data.load");
        assert_eq!(s.names, ["cfg"]);

        assert!(main_let_setup(&format!("{HEAD}main =\n    App.run appDef\n")).is_none());
    }

    /// A name an argument binds itself is its own, wherever it binds it: a bind
    /// line, a record field pattern, an alias.
    #[test]
    fn names_bound_inside_an_argument_include_bind_lines_and_record_fields() {
        let src = "module M exposing (..)\n\nf =\n    \\({ a } as r) ->\n        let\n            b <- Just a\n            c = 1\n        in\n        Just (b + c)\n";
        let file = parse(src);
        let mut names: Vec<String> = crate::cst_names::names_bound_inside(file.syntax())
            .into_iter()
            .collect();
        names.sort();
        assert_eq!(names, ["a", "b", "c", "r"]);
    }

    /// `main = start`, `start = setup |> Task.andThen runIt`, `runIt _ =
    /// App.run app` carries `setup` and drops both bindings (v0.29.2 second
    /// Judge, gap 3).
    #[test]
    fn main_run_chain_follows_a_binding_into_a_named_continuation() {
        let src = "module Main exposing (main)\n\nimport Std.App as App\nimport Sky.Core.Task as Task\n\n\
                   setup =\n    Task.succeed ()\n\n\
                   start =\n    setup |> Task.andThen runIt\n\n\
                   runIt _ =\n    App.run app\n\n\
                   main =\n    start\n";
        let chain = main_run_chain(src).expect("the chain is carried");
        assert_eq!(chain.setup.map(|s| s.text).as_deref(), Some("setup"));
        let mut carriers = chain.carriers.clone();
        carriers.sort();
        assert_eq!(carriers, vec!["runIt".to_string(), "start".to_string()]);
    }

    /// Every form the refusal lists is carried, and a form outside the list
    /// is refused with the list (Judge round 7: the prefix form carried but
    /// the refusal did not name it).
    #[test]
    fn every_form_the_refusal_lists_is_carried() {
        let pre = "module Main exposing (main)\n\nimport Std.App as App\nimport Sky.Core.Task as Task\n\n\
                   setup =\n    Task.succeed ()\n\n";
        for form in CARRIED_FORMS {
            let (body, extra) = match form.split_once("(with ") {
                Some((b, w)) => (b.trim(), w.trim_end_matches(')').trim()),
                None => (form.split("   (").next().unwrap().trim(), ""),
            };
            let src = if body == "start" {
                format!(
                    "{pre}start =\n    setup |> Task.andThen (\\_ -> App.run app)\n\nmain =\n    start\n"
                )
            } else if extra.starts_with("runIt") {
                format!("{pre}runIt _ =\n    App.run app\n\nmain =\n    {body}\n")
            } else if body.starts_with("let _") {
                format!("{pre}main =\n    let\n        _ =\n            setup\n    in\n    App.run app\n")
            } else {
                format!("{pre}main =\n    {body}\n")
            };
            let chain = main_run_chain(&src)
                .unwrap_or_else(|e| panic!("the listed form `{form}` is refused:\n{src}\n{e}"));
            if !body.starts_with("let _") {
                assert_eq!(
                    chain.setup.map(|s| s.text).as_deref(),
                    Some("setup"),
                    "the listed form `{form}` does not carry its setup:\n{src}"
                );
            }
        }
        let bad = "module Main exposing (main)\n\nimport Std.App as App\nimport Sky.Core.Task as Task\n\n\
                   main =\n    App.run app |> Task.map identity\n";
        let e = main_run_chain(bad).expect_err("Task.map around App.run must be refused");
        for form in CARRIED_FORMS {
            assert!(
                e.contains(&format!("main = {form}")),
                "`{form}` not listed:\n{e}"
            );
        }
    }

    #[test]
    fn follows_a_helper_and_keeps_step_order() {
        let src = format!(
            "{HEAD}appDef =\n    App.app {{ init = init, update = update, view = view, subscriptions = subs }}\n        |> App.withNotFound ()\n        |> secured\n        |> App.withConfig cfg\n\n\nsecured a =\n    a |> App.withGuard guard\n\n\nmain =\n    App.run appDef\n"
        );
        let v = read_app_value(&src, &all).unwrap();
        let names: Vec<&str> = v.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["withNotFound", "withGuard", "withConfig"]);
        assert_eq!(v.steps[1].args[0].text, "guard");
        assert_eq!(v.value_bindings, ["appDef"]);
        assert_eq!(v.builder, "app");
    }

    #[test]
    fn a_param_used_inside_a_larger_argument_fails_closed() {
        let src = format!(
            "{HEAD}appDef =\n    wrap guard (App.app {{ init = init, update = update, view = view, subscriptions = subs }})\n\n\nwrap g a =\n    a |> App.withGuard (\\m mo -> g m mo)\n\n\nmain =\n    App.run appDef\n"
        );
        let e = read_app_value(&src, &all).unwrap_err();
        assert!(e.contains("`g`"), "{e}");
    }

    #[test]
    fn run_refs_skip_comments_strings_and_import_lines() {
        let src = "module Main exposing (main)\n\nimport Std.App as App exposing (run)\n\n\n-- App.run in a comment\nmain =\n    let\n        s = \"App.run\"\n    in\n    run appDef\n";
        let refs = run_refs(src);
        assert_eq!(refs.len(), 1, "{refs:?}");
        assert_eq!(&src[refs[0].start..refs[0].end], "run");
    }

    #[test]
    fn render_binding_keeps_relative_layout() {
        let t = ArgText {
            text: "(\\m ->\n            case m of\n                A ->\n                    1\n            )".to_string(),
            col: 30,
        };
        let b = t.render_binding("x_");
        assert!(b.starts_with("x_ =\n"), "{b}");
        assert!(b.contains("\n    case m of\n        A ->\n"), "{b}");
    }

    // ---- static builder arguments (App.withAppUrl) ----

    fn url_app(step: &str, extra: &str) -> String {
        format!(
            "{HEAD}appDef =\n    App.app {{ init = init, update = update, view = view, subscriptions = subs }}\n        |> App.withNotFound ()\n{step}\n\n\n{extra}main =\n    App.run appDef\n"
        )
    }

    #[test]
    fn a_literal_builder_argument_is_read_statically() {
        let src = url_app("        |> App.withAppUrl \"https://example.test/\"", "");
        assert_eq!(
            builder_string_arg(&src, "withAppUrl").unwrap().as_deref(),
            Some("https://example.test/")
        );
    }

    #[test]
    fn a_top_level_string_constant_is_followed() {
        let src = url_app(
            "        |> App.withAppUrl backendUrl",
            "backendUrl : String\nbackendUrl =\n    realUrl\n\n\nrealUrl =\n    \"https://example.test/app\"\n\n\n",
        );
        assert_eq!(
            builder_string_arg(&src, "withAppUrl").unwrap().as_deref(),
            Some("https://example.test/app")
        );
    }

    #[test]
    fn a_builder_applied_through_a_helper_is_followed() {
        let src = url_app(
            "        |> pointAt \"http://example.test:8000/\"",
            "pointAt u a =\n    a |> App.withAppUrl u\n\n\n",
        );
        assert_eq!(
            builder_string_arg(&src, "withAppUrl").unwrap().as_deref(),
            Some("http://example.test:8000/")
        );
    }

    #[test]
    fn the_last_builder_application_wins_and_absence_is_none() {
        let src = url_app(
            "        |> App.withAppUrl \"https://a.example.test/\"\n        |> App.withAppUrl \"https://b.example.test/\"",
            "",
        );
        assert_eq!(
            builder_string_arg(&src, "withAppUrl").unwrap().as_deref(),
            Some("https://b.example.test/")
        );
        let none = url_app("", "");
        assert_eq!(builder_string_arg(&none, "withAppUrl").unwrap(), None);
    }

    #[test]
    fn a_no_argument_builder_is_found_directly_and_through_a_helper() {
        let direct = url_app("        |> App.withBundledClient", "");
        assert!(has_builder(&direct, "withBundledClient").unwrap());
        let helper = url_app(
            "        |> offline",
            "offline a =\n    a |> App.withBundledClient\n\n\n",
        );
        assert!(has_builder(&helper, "withBundledClient").unwrap());
        let none = url_app("", "");
        assert!(!has_builder(&none, "withBundledClient").unwrap());
    }

    #[test]
    fn string_literal_escapes_are_decoded() {
        let src = url_app(
            "        |> App.withAppUrl \"https://example.test/a\\\"b\"",
            "",
        );
        assert_eq!(
            builder_string_arg(&src, "withAppUrl").unwrap().as_deref(),
            Some("https://example.test/a\"b")
        );
    }

    #[test]
    fn a_run_time_value_is_refused_with_the_reason() {
        for (step, extra) in [
            (
                "        |> App.withAppUrl (String.toLower \"HTTPS://EXAMPLE.TEST/\")",
                "",
            ),
            (
                "        |> App.withAppUrl (base ++ \"/\")",
                "base =\n    \"https://example.test\"\n\n\n",
            ),
            (
                "        |> App.withAppUrl urlFor",
                "urlFor x =\n    x\n\n\n",
            ),
            ("        |> App.withAppUrl Config.url", ""),
        ] {
            let src = url_app(step, extra);
            let err = builder_string_arg(&src, "withAppUrl").unwrap_err();
            assert!(
                err.contains("run time")
                    || err.contains("function")
                    || err.contains("another module"),
                "{step}: {err}"
            );
        }
    }

    #[test]
    fn a_self_referencing_constant_does_not_loop() {
        let src = url_app(
            "        |> App.withAppUrl a",
            "a =\n    b\n\n\nb =\n    a\n\n\n",
        );
        assert!(builder_string_arg(&src, "withAppUrl").is_err());
    }

    /// The split calls `init` / `update` by name, so the synthesised client
    /// entry defines them whatever form the App record held (v0.27.0: an
    /// inline `init` gave `Undefined name: init` in the backend).
    #[test]
    fn config_fields_get_their_canonical_top_level_name() {
        let src = "module Main exposing (main)\n\n\nstep : Msg -> Model -> ( Model, Cmd Msg )\nstep msg model =\n    case msg of\n        Go ->\n            ( model, Cmd.none )\n";
        // Already canonical, and its eta-expansion.
        assert_eq!(
            canonical_config_binding(src, "", "init", "init", 1),
            Ok(None)
        );
        assert_eq!(
            canonical_config_binding(src, "", "(\\msg model -> update msg model)", "update", 2),
            Ok(None)
        );
        // An inline lambda becomes a function, its body kept.
        let b =
            canonical_config_binding(src, "", "(\\_ -> ( { out = \"\" }, Cmd.none ))", "init", 1)
                .unwrap()
                .unwrap();
        assert_eq!(b, "init _ =\n    ( { out = \"\" }, Cmd.none )\n");
        // A function under another name is copied, annotation included.
        let b = canonical_config_binding(src, "", "step", "update", 2)
            .unwrap()
            .unwrap();
        assert!(
            b.starts_with(
                "update : Msg -> Model -> ( Model, Cmd Msg )\nupdate msg model =\n    case msg of"
            ),
            "{b}"
        );
        // A hoisted multi-line lambda binding.
        let hoisted = "spaHoist_init_ =\n    \\_ ->\n        ( 0, Cmd.none )\n";
        let b = canonical_config_binding(src, hoisted, "spaHoist_init_", "init", 1)
            .unwrap()
            .unwrap();
        assert_eq!(b, "init _ =\n    ( 0, Cmd.none )\n");
        // An imported or opaque function is eta-expanded to the field's arity.
        let b = canonical_config_binding(src, "", "start", "init", 1)
            .unwrap()
            .unwrap();
        assert_eq!(b, "init spaA0_ =\n    (start) spaA0_\n");
        // A different top-level `update` cannot be displaced.
        let clash = format!("{src}\n\nupdate : Int\nupdate =\n    1\n");
        assert!(canonical_config_binding(&clash, "", "step", "update", 2).is_err());
    }
}
