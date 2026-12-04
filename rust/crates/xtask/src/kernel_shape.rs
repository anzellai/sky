//! `xtask kernel-shape` — every stdlib kernel returns what its Sky annotation
//! says (v0.32.6 P14).
//!
//! A kernel is typed ONLY by its annotation: `length : String -> Int` over
//! `Ffi.kernel "String_length"`, or a `name : Type` line of a kernel module.
//! The checker cannot compare the annotation with the Go function behind it
//! (docs/rust-rewrite/06-type-system.md, "Sky.Ffi"), and the lowering narrows
//! the kernel's erased `any` result to the annotated Go type (doc 14 §4.4,
//! R5). A wrong annotation is a soundness bug: a call the checker accepts
//! fails, or reads a value of another type, at run time. This gate checks the
//! annotations against the runtime in two ways:
//!
//! * **Typed twins.** Each typed twin the lowering may call in place of an
//!   erased kernel (`kernel_typed_return_twin` in `lower/src/lower.rs`, doc 14
//!   §5.3) has a Go result type. It must be the Go type of the kernel's
//!   annotated result, wherever that result is concrete (no type variable, no
//!   stdlib ADT).
//! * **Calls.** Each pure first-order kernel (no function parameter, every
//!   parameter a value the gate can build: Int, Float, String, Bool, Char,
//!   (), List, Maybe, a tuple, `Dict String v`; a type variable is Int) is
//!   called twice with generated arguments, a typical set and an edge set. A
//!   Task it returns is forced only for the read-only effects (clock,
//!   randomness, ids, environment). The result must conform to the annotated
//!   result (`rt.conformsTo`, `runtime-go/rt/shape_conform.go`). A panic that
//!   is one of the loud-by-design classes (DivisionByZero, NumericOverflow, …)
//!   is accepted; any other panic fails.
//!
//! The generated test is not written into the tree: `go test -overlay` adds it
//! to `runtime-go/rt` from a temp dir. Every kernel the gate does not call is
//! counted, with the reason, and the counts are in doc 06.
//!
//! One assertion per call case and one per compared twin: EXACT
//! ([`crate::harness::bodies::KERNEL_SHAPE_EXPECTED`]); it moves when the
//! kernel surface moves.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use syntax::ast::{self, AstNode};

/// One kernel: its Sky name, the runtime symbol (no `rt.`), the annotation.
#[derive(Clone, Debug)]
pub struct Kernel {
    pub qualified: String,
    pub sym: String,
    pub sig: String,
}

/// A parsed annotation type.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Fun(Box<Ty>, Box<Ty>),
    Con(String, Vec<Ty>),
    Var(String),
    Tuple(Vec<Ty>),
    Unit,
    Record,
}

// ---- the annotation parser ------------------------------------------------

fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '-' && cs.get(i + 1) == Some(&'>') {
            out.push("->".into());
            i += 2;
        } else if c == '-' && cs.get(i + 1) == Some(&'-') {
            // a comment to the end of the line
            while i < cs.len() && cs[i] != '\n' {
                i += 1;
            }
        } else if "(),{}:|".contains(c) {
            out.push(c.to_string());
            i += 1;
        } else {
            let start = i;
            while i < cs.len() && (cs[i].is_alphanumeric() || cs[i] == '_' || cs[i] == '.') {
                i += 1;
            }
            if i == start {
                i += 1;
                continue;
            }
            out.push(cs[start..i].iter().collect());
        }
    }
    out
}

struct P {
    t: Vec<String>,
    i: usize,
}

impl P {
    fn peek(&self) -> Option<&str> {
        self.t.get(self.i).map(|s| s.as_str())
    }
    fn ty(&mut self) -> Option<Ty> {
        let a = self.app()?;
        if self.peek() == Some("->") {
            self.i += 1;
            let b = self.ty()?;
            return Some(Ty::Fun(Box::new(a), Box::new(b)));
        }
        Some(a)
    }
    fn app(&mut self) -> Option<Ty> {
        let head = self.atom()?;
        if let Ty::Con(name, args) = &head {
            if args.is_empty() {
                let mut args = Vec::new();
                while let Some(t) = self.peek() {
                    if t == "(" || t == "{" || is_name(t) {
                        args.push(self.atom()?);
                    } else {
                        break;
                    }
                }
                return Some(Ty::Con(name.clone(), args));
            }
        }
        Some(head)
    }
    fn atom(&mut self) -> Option<Ty> {
        let t = self.peek()?.to_string();
        self.i += 1;
        match t.as_str() {
            "(" => {
                if self.peek() == Some(")") {
                    self.i += 1;
                    return Some(Ty::Unit);
                }
                let mut xs = vec![self.ty()?];
                while self.peek() == Some(",") {
                    self.i += 1;
                    xs.push(self.ty()?);
                }
                if self.peek() != Some(")") {
                    return None;
                }
                self.i += 1;
                Some(if xs.len() == 1 {
                    xs.pop()?
                } else {
                    Ty::Tuple(xs)
                })
            }
            "{" => {
                let mut depth = 1;
                while depth > 0 {
                    match self.peek()? {
                        "{" => depth += 1,
                        "}" => depth -= 1,
                        _ => {}
                    }
                    self.i += 1;
                }
                Some(Ty::Record)
            }
            _ if is_name(&t) => {
                let last = t.rsplit('.').next().unwrap_or(&t).to_string();
                if last.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
                    Some(Ty::Var(last))
                } else {
                    Some(Ty::Con(last, Vec::new()))
                }
            }
            _ => None,
        }
    }
}

fn is_name(t: &str) -> bool {
    t.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
}

/// Parse an annotation; `None` when the gate cannot read it.
pub fn parse_ty(sig: &str) -> Option<Ty> {
    let mut p = P {
        t: tokens(sig),
        i: 0,
    };
    let t = p.ty()?;
    (p.i == p.t.len()).then_some(t)
}

fn spine(t: &Ty) -> (Vec<&Ty>, &Ty) {
    let mut ps = Vec::new();
    let mut cur = t;
    while let Ty::Fun(a, b) = cur {
        ps.push(a.as_ref());
        cur = b;
    }
    (ps, cur)
}

fn has_fun(t: &Ty) -> bool {
    match t {
        Ty::Fun(..) => true,
        Ty::Con(_, xs) | Ty::Tuple(xs) => xs.iter().any(has_fun),
        _ => false,
    }
}

fn vars(t: &Ty, out: &mut BTreeSet<String>) {
    match t {
        Ty::Var(v) => {
            out.insert(v.clone());
        }
        Ty::Fun(a, b) => {
            vars(a, out);
            vars(b, out);
        }
        Ty::Con(_, xs) | Ty::Tuple(xs) => xs.iter().for_each(|x| vars(x, out)),
        _ => {}
    }
}

// ---- generated arguments and expected shapes ------------------------------

/// A Go expression of type `any` holding a value of `t`; `edge` picks the
/// edge set (zero, empty, Nothing, false). `None`: the gate cannot build one.
fn gen(t: &Ty, edge: bool) -> Option<String> {
    Some(match t {
        Ty::Var(_) => gen(&Ty::Con("Int".into(), vec![]), edge)?,
        Ty::Unit => "any(struct{}{})".into(),
        Ty::Tuple(xs) if xs.len() == 2 || xs.len() == 3 => {
            let parts: Option<Vec<String>> = xs.iter().map(|x| gen(x, edge)).collect();
            let parts = parts?;
            let n = xs.len();
            let tys = vec!["any"; n].join(", ");
            let fields: Vec<String> = parts
                .iter()
                .enumerate()
                .map(|(i, p)| format!("V{i}: {p}"))
                .collect();
            format!("any(T{n}[{tys}]{{{}}})", fields.join(", "))
        }
        Ty::Con(name, args) => match (name.as_str(), args.as_slice()) {
            ("Int", []) => if edge { "any(0)" } else { "any(42)" }.into(),
            ("Float", []) => if edge { "any(0.0)" } else { "any(2.5)" }.into(),
            ("String", []) => if edge {
                "any(\"\")"
            } else {
                "any(\"héllo, wörld 42\")"
            }
            .into(),
            ("Bool", []) => if edge { "any(false)" } else { "any(true)" }.into(),
            ("Char", []) => if edge {
                "any(rune(' '))"
            } else {
                "any(rune('é'))"
            }
            .into(),
            ("List", [a]) => {
                if edge {
                    "any([]any{})".into()
                } else {
                    format!("any([]any{{{}, {}}})", gen(a, false)?, gen(a, true)?)
                }
            }
            ("Maybe", [a]) => {
                if edge {
                    "any(Nothing[any]())".into()
                } else {
                    format!("any(Just[any]({}))", gen(a, false)?)
                }
            }
            ("Dict", [Ty::Con(k, ka), v]) if k == "String" && ka.is_empty() => {
                if edge {
                    "any(map[string]any{})".into()
                } else {
                    format!("any(map[string]any{{\"k\": {}}})", gen(v, false)?)
                }
            }
            _ => return None,
        },
        _ => return None,
    })
}

/// The `rt.conformsTo` shape of `t`; a variable is Int when the parameters
/// bind it (they are generated as Int), else `Any`.
fn shape(t: &Ty, bound: &BTreeSet<String>) -> String {
    match t {
        Ty::Var(v) if bound.contains(v) => "Int".into(),
        Ty::Var(_) | Ty::Record | Ty::Fun(..) => "Any".into(),
        Ty::Unit => "Unit".into(),
        Ty::Tuple(xs) => format!(
            "Tuple({})",
            xs.iter()
                .map(|x| shape(x, bound))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Ty::Con(name, args) => {
            let a: Vec<String> = args.iter().map(|x| shape(x, bound)).collect();
            match (name.as_str(), a.len()) {
                ("Int" | "Float" | "String" | "Bool" | "Char" | "Error", 0) => name.clone(),
                ("List" | "Maybe", 1) | ("Result" | "Task" | "Dict", 2) => {
                    format!("{name}({})", a.join(","))
                }
                _ => "Any".into(),
            }
        }
    }
}

/// A Task kernel the gate may force: a read-only effect.
fn safe_effect(qualified: &str) -> bool {
    let (module, name) = qualified.rsplit_once('.').unwrap_or(("", qualified));
    let module = module.rsplit('.').next().unwrap_or(module);
    matches!(module, "Time" | "Random" | "Uuid")
        && !name.contains("sleep")
        && !name.contains("every")
        || (module == "System" && name.starts_with("getenv"))
}

/// What the gate does with one kernel.
#[derive(Debug, PartialEq)]
pub enum Plan {
    /// Call it with these argument sets and check the result against `shape`.
    Call {
        sets: Vec<Vec<String>>,
        shape: String,
    },
    /// Not called, with the reason.
    Skip(&'static str),
}

/// Kernels whose Int parameter is a work factor: a generated 42 is 2^42
/// bcrypt rounds, which never finishes. Their result shape is the one
/// `Auth.hashPassword` (a fixed cost, called here) returns.
const WORK_FACTOR: &[&str] = &["Auth_hashPasswordCost"];

/// Kernels whose annotation is knowingly not their runtime shape, each with
/// the open item that fixes it. The report lists them on every run.
/// `Live.lifecycle : msg -> msg` returns the runtime's `lifecycleMsg`
/// wrapper; the Sky.Live dispatcher unwraps it before `update`, and every
/// stdlib slot it passes through is an erased `msg`, so no narrowing meets
/// it in the stdlib. A typed slot in app code would (v0.32.6, reported to the
/// release lead: the fix is in the runtime's coercion of a lifecycleMsg).
pub const KNOWN_WRAPPERS: &[&str] = &["Live_lifecycle"];

pub fn plan(k: &Kernel, erased: &BTreeMap<String, usize>) -> Plan {
    if WORK_FACTOR.contains(&k.sym.as_str()) {
        return Plan::Skip("a work-factor parameter (a generated value never finishes)");
    }
    if KNOWN_WRAPPERS.contains(&k.sym.as_str()) {
        return Plan::Skip(
            "KNOWN EXCEPTION: an identity-typed tag the runtime wraps (Live.lifecycle)",
        );
    }
    let Some(t) = parse_ty(&k.sig) else {
        return Plan::Skip("annotation the gate cannot read");
    };
    let (params, result) = spine(&t);
    let Some(&arity) = erased.get(&k.sym) else {
        return Plan::Skip("no erased runtime function of that name");
    };
    // A leading `()` parameter may be absent from the Go function.
    let params: Vec<&Ty> = if arity + 1 == params.len() && params.first() == Some(&&Ty::Unit) {
        params[1..].to_vec()
    } else {
        params
    };
    if params.len() != arity {
        return Plan::Skip("arity differs from the runtime (kernel_signature_runtime_arity)");
    }
    if params.iter().any(|p| has_fun(p)) || has_fun(result) {
        return Plan::Skip("higher-order");
    }
    if matches!(result, Ty::Con(n, _) if n == "Task") && !safe_effect(&k.qualified) {
        return Plan::Skip("an effect the gate does not run");
    }
    let mut bound = BTreeSet::new();
    params.iter().for_each(|p| vars(p, &mut bound));
    let shape = shape(result, &bound);
    if shape == "Any" {
        return Plan::Skip("result has no checkable shape (a variable or an opaque type)");
    }
    let mut sets = Vec::new();
    for edge in [false, true] {
        let args: Option<Vec<String>> = params.iter().map(|p| gen(p, edge)).collect();
        match args {
            Some(a) => sets.push(a),
            None => return Plan::Skip("a parameter the gate cannot build"),
        }
    }
    if params.is_empty() {
        sets.truncate(1);
    }
    Plan::Call { sets, shape }
}

// ---- collecting kernels ---------------------------------------------------

fn sky_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut es: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    es.sort();
    for p in es {
        if p.is_dir() {
            sky_files(&p, out);
        } else if p.extension().and_then(|x| x.to_str()) == Some("sky") {
            out.push(p);
        }
    }
}

fn module_of(root: &Path, file: &Path) -> String {
    file.strip_prefix(root.join("sky-stdlib"))
        .unwrap_or(file)
        .with_extension("")
        .to_string_lossy()
        .replace('/', ".")
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every annotated stdlib kernel: the advertised members of the kernel
/// modules, and each def whose whole body is `Ffi.kernel "Sym"` applied to
/// its own parameters.
pub fn kernels(root: &Path) -> Vec<Kernel> {
    let kernel_paths: BTreeMap<&str, &str> = hir::KERNEL_MODULES.iter().copied().collect();
    let mut files = Vec::new();
    sky_files(&root.join("sky-stdlib"), &mut files);
    let mut out: BTreeMap<String, Kernel> = BTreeMap::new();
    for f in files {
        let Ok(src) = fs::read_to_string(&f) else {
            continue;
        };
        let module = module_of(root, &f);
        let parse = syntax::parse(&src, base::FileId(0));
        let Some(file) = ast::SourceFile::cast(parse.syntax()) else {
            continue;
        };
        let mut annos: BTreeMap<String, String> = BTreeMap::new();
        let mut bodies: BTreeMap<String, String> = BTreeMap::new();
        for d in file.decls() {
            match d {
                ast::Decl::TypeAnno(a) => {
                    if let (Some(n), Some(t)) = (a.name(), a.ty()) {
                        annos.insert(n.text().to_string(), t.syntax().text().to_string());
                    }
                }
                ast::Decl::Value(v) => {
                    let Some(n) = v.name() else { continue };
                    let params = v
                        .params()
                        .map(|p| collapse(&p.syntax().text().to_string()))
                        .unwrap_or_default();
                    let body = v
                        .body()
                        .map(|b| collapse(&b.syntax().text().to_string()))
                        .unwrap_or_default();
                    let Some(rest) = body.strip_prefix("Ffi.kernel \"") else {
                        continue;
                    };
                    let Some((sym, applied)) = rest.split_once('"') else {
                        continue;
                    };
                    if applied.trim() == params.trim() {
                        bodies.insert(n.text().to_string(), sym.to_string());
                    }
                }
                _ => {}
            }
        }
        for (name, sym) in &bodies {
            if let Some(sig) = annos.get(name) {
                out.entry(sym.clone()).or_insert(Kernel {
                    qualified: format!("{module}.{name}"),
                    sym: sym.clone(),
                    sig: sig.clone(),
                });
            }
        }
        if let Some(pseudo) = kernel_paths.get(module.as_str()) {
            let advertised = hir::kernel_functions(pseudo).unwrap_or(&[]);
            for (name, sig) in &annos {
                if bodies.contains_key(name) || !advertised.contains(&name.as_str()) {
                    continue;
                }
                let sym = lower::kernel::kernel_go_name(pseudo, name);
                let sym = sym.strip_prefix("rt.").unwrap_or(&sym).to_string();
                out.entry(sym.clone()).or_insert(Kernel {
                    qualified: format!("{module}.{name}"),
                    sym,
                    sig: sig.clone(),
                });
            }
        }
    }
    out.into_values().collect()
}

// ---- the runtime ------------------------------------------------------------

fn host_go_files(root: &Path) -> Vec<(String, String)> {
    let dir = root.join("runtime-go").join("rt");
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(&dir) else {
        return out;
    };
    let mut es: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    es.sort();
    for p in es {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if !name.ends_with(".go") || name.ends_with("_test.go") {
            continue;
        }
        let Ok(src) = fs::read_to_string(&p) else {
            continue;
        };
        let tag = src
            .lines()
            .take_while(|l| l.starts_with("//") || l.trim().is_empty())
            .find_map(|l| l.strip_prefix("//go:build "))
            .unwrap_or("");
        let host_only_excluded = tag.contains("js") && !tag.contains("!js")
            || tag.contains("wasm") && !tag.contains("!wasm");
        if host_only_excluded {
            continue;
        }
        out.push((name, src));
    }
    out
}

/// `func Name(a, b any) any {` — every parameter `any`, one `any` result.
fn erased_head(line: &str) -> Option<(String, usize)> {
    let rest = line.strip_prefix("func ")?;
    let (name, rest) = rest.split_once('(')?;
    if !name.chars().all(|c| c.is_alphanumeric() || c == '_') || name.is_empty() {
        return None;
    }
    let (params, after) = rest.split_once(')')?;
    if after.trim() != "any {" {
        return None;
    }
    let params = params.trim();
    if params.is_empty() {
        return Some((name.to_string(), 0));
    }
    let groups: Vec<&str> = params.split(',').map(|s| s.trim()).collect();
    if groups.iter().any(|g| g.contains("...")) || !groups.last()?.ends_with(" any") {
        return None;
    }
    for g in &groups {
        let parts: Vec<&str> = g.split_whitespace().collect();
        if parts.len() == 2 && parts[1] != "any" {
            return None;
        }
    }
    Some((name.to_string(), groups.len()))
}

/// The erased host kernels: name -> parameter count.
pub fn erased_kernels(root: &Path) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for (_, src) in host_go_files(root) {
        for l in src.lines() {
            if let Some((n, a)) = erased_head(l) {
                out.insert(n, a);
            }
        }
    }
    out
}

/// The Go result type of a runtime function, as written (`int`,
/// `SkyMaybe[string]`).
fn go_result(root: &Path, name: &str) -> Option<String> {
    let head = format!("func {name}(");
    let head_gen = format!("func {name}[");
    for (_, src) in host_go_files(root) {
        for l in src.lines() {
            if !(l.starts_with(&head) || l.starts_with(&head_gen)) {
                continue;
            }
            // skip type parameters, then the parameter list, to its `)`
            let mut s = &l[5 + name.len()..];
            if s.starts_with('[') {
                let close = matching(s, '[', ']')?;
                s = &s[close + 1..];
            }
            let close = matching(s, '(', ')')?;
            let after = &s[close + 1..];
            let ret = after.split('{').next().unwrap_or("").trim();
            return Some(ret.to_string());
        }
    }
    None
}

fn matching(s: &str, open: char, close: char) -> Option<usize> {
    let mut d = 0;
    for (i, c) in s.char_indices() {
        if c == open {
            d += 1;
        } else if c == close {
            d -= 1;
            if d == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// The Go type of a concrete annotation type, as the runtime writes it;
/// `None` when it holds a variable, a record or a stdlib ADT.
fn go_of(t: &Ty) -> Option<String> {
    Some(match t {
        Ty::Unit => "struct{}".into(),
        Ty::Con(n, a) => match (n.as_str(), a.as_slice()) {
            ("Int", []) => "int".into(),
            ("Float", []) => "float64".into(),
            ("String", []) => "string".into(),
            ("Bool", []) => "bool".into(),
            ("Char", []) => "rune".into(),
            ("List", [x]) => format!("[]{}", go_of(x)?),
            ("Maybe", [x]) => format!("SkyMaybe[{}]", go_of(x)?),
            _ => return None,
        },
        _ => return None,
    })
}

/// `(erased symbol, twin symbol)` of each typed twin the lowering may call,
/// read from `kernel_typed_return_twin` in `lower/src/lower.rs`.
pub fn typed_twins(root: &Path) -> Vec<(String, String)> {
    let src = fs::read_to_string(root.join("rust/crates/lower/src/lower.rs")).unwrap_or_default();
    let Some(start) = src.find("fn kernel_typed_return_twin(") else {
        return Vec::new();
    };
    let body = &src[start..];
    let end = body.find("\n}\n").unwrap_or(body.len());
    let body = &body[..end];
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(off) = body[from..].find("=> twin(") {
        let at = from + off;
        let before = &body[..at];
        let erased = before
            .rfind("(\"rt.")
            .and_then(|p| before[p + 5..].split_once('"').map(|(s, _)| s.to_string()));
        let twin = body[at..]
            .split_once("\"rt.")
            .and_then(|(_, r)| r.split_once('"').map(|(s, _)| s.to_string()));
        if let (Some(e), Some(t)) = (erased, twin) {
            out.push((e, t));
        }
        from = at + 1;
    }
    out
}

// ---- the gate -------------------------------------------------------------

/// The gate's verdict: (passed, assertions, report).
pub fn check_body(root: &Path) -> (bool, u64, String) {
    let ks = kernels(root);
    let erased = erased_kernels(root);
    let by_sym: BTreeMap<&str, &Kernel> = ks.iter().map(|k| (k.sym.as_str(), k)).collect();
    let mut report = String::new();
    let mut failures: Vec<String> = Vec::new();
    let mut assertions = 0u64;

    // ---- typed twins ----
    let mut twins_compared = 0;
    let mut twins_skipped = 0;
    for (e, t) in typed_twins(root) {
        let Some(k) = by_sym.get(e.as_str()) else {
            twins_skipped += 1;
            continue;
        };
        let Some(ty) = parse_ty(&k.sig) else {
            twins_skipped += 1;
            continue;
        };
        let (_, result) = spine(&ty);
        let (Some(want), Some(got)) = (go_of(result), go_result(root, &t)) else {
            twins_skipped += 1;
            continue;
        };
        twins_compared += 1;
        assertions += 1;
        let got_n = got.replace("int32", "rune");
        if got_n != want {
            failures.push(format!(
                "{} : {} — the typed twin rt.{t} returns `{got}`, the annotation says `{want}`",
                k.qualified,
                collapse(&k.sig)
            ));
        }
    }

    // ---- calls ----
    let mut cases = Vec::new();
    let mut skipped: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for k in &ks {
        match plan(k, &erased) {
            Plan::Call { sets, shape } => cases.push((k, sets, shape)),
            Plan::Skip(why) => skipped.entry(why).or_default().push(k.qualified.clone()),
        }
    }
    let test = generated_test(&cases);
    let (ok, out) = run_go(root, &test);
    let mut called = 0u64;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("KSHAPE ") {
            called += 1;
            if !rest.starts_with("OK ") {
                failures.push(rest.to_string());
            }
        }
    }
    let expected_calls: u64 = cases.iter().map(|(_, s, _)| s.len() as u64).sum();
    assertions += called;
    if !ok || called != expected_calls {
        failures.push(format!(
            "the generated go test ran {called} of {expected_calls} call cases{}",
            if ok {
                String::new()
            } else {
                format!(":\n{}", tail(&out))
            }
        ));
    }

    let uncovered: usize = skipped.values().map(|v| v.len()).sum();
    report.push_str(&format!(
        "kernel-shape: {} annotated kernels; {} called ({expected_calls} call cases), {uncovered} not called; \
         {twins_compared} typed twins compared, {twins_skipped} not comparable\n",
        ks.len(),
        cases.len()
    ));
    for (why, names) in &skipped {
        report.push_str(&format!("  not called, {why}: {}\n", names.len()));
    }
    for f in &failures {
        report.push_str(&format!("  FAIL {f}\n"));
    }
    (failures.is_empty(), assertions, report)
}

fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

fn go_str(s: &str) -> String {
    format!("{s:?}")
}

fn generated_test(cases: &[(&Kernel, Vec<Vec<String>>, String)]) -> String {
    let mut s = String::from(
        "package rt\n\n// Generated by `xtask kernel-shape`; never written into the tree.\n\n\
         import (\n\t\"fmt\"\n\t\"testing\"\n)\n\n\
         type kshapeCase struct {\n\tname, shape string\n\tcall  func() any\n}\n\n\
         func kshapeRun(c kshapeCase) (out string) {\n\
         \tdefer func() {\n\t\tif r := recover(); r != nil {\n\
         \t\t\tif kind, _ := loudPanicClass(fmt.Sprintf(\"%v\", r)); kind != \"\" {\n\
         \t\t\t\tout = \"OK \" + c.name + \" (classified \" + kind + \")\"\n\t\t\t\treturn\n\t\t\t}\n\
         \t\t\tout = fmt.Sprintf(\"%s : %s — unclassified panic: %.200v\", c.name, c.shape, r)\n\t\t}\n\t}()\n\
         \tv := c.call()\n\
         \tif why := conformsTo(v, c.shape); why != \"\" {\n\
         \t\treturn fmt.Sprintf(\"%s : %s — %s\", c.name, c.shape, why)\n\t}\n\
         \treturn \"OK \" + c.name\n}\n\n\
         func TestKernelShapeGen(t *testing.T) {\n\tcases := []kshapeCase{\n",
    );
    for (k, sets, shape) in cases {
        for (i, args) in sets.iter().enumerate() {
            s.push_str(&format!(
                "\t\t{{{}, {}, func() any {{ return {}({}) }}}},\n",
                go_str(&format!("{}#{i}", k.qualified)),
                go_str(shape),
                k.sym,
                args.join(", ")
            ));
        }
    }
    s.push_str(
        "\t}\n\tfor _, c := range cases {\n\t\tfmt.Println(\"KSHAPE \" + kshapeRun(c))\n\t}\n}\n",
    );
    s
}

fn run_go(root: &Path, test: &str) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("sky-kernel-shape-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let gen = dir.join("kernel_shape_gen_test.go");
    if fs::write(&gen, test).is_err() {
        return (false, "cannot write the generated test".into());
    }
    let target = root.join("runtime-go/rt/zz_kernel_shape_gen_test.go");
    let overlay = dir.join("overlay.json");
    let json =
        serde_json::json!({ "Replace": { target.to_string_lossy(): gen.to_string_lossy() } });
    if fs::write(&overlay, json.to_string()).is_err() {
        return (false, "cannot write the overlay".into());
    }
    let out = Command::new("go")
        .args([
            "test",
            "-count=1",
            "-timeout=600s",
            "-overlay",
            &overlay.to_string_lossy(),
            "-run",
            "^TestKernelShapeGen$",
            "-v",
            "./rt/",
        ])
        .current_dir(root.join("runtime-go"))
        .env("SKY_TEST_MODE", "1")
        .output();
    if let Ok(keep) = std::env::var("SKY_KERNEL_SHAPE_KEEP") {
        let _ = fs::copy(&gen, Path::new(&keep).join("kernel_shape_gen_test.go"));
        if let Ok(o) = &out {
            let _ = fs::write(
                Path::new(&keep).join("go-test.out"),
                [o.stdout.as_slice(), o.stderr.as_slice()].concat(),
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
    match out {
        Ok(o) => (
            o.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(e) => (
            false,
            format!("cannot run go (a Go toolchain is required): {e}"),
        ),
    }
}

pub fn run(_args: &[String], root: &Path) -> i32 {
    let (ok, n, report) = check_body(root);
    print!("{report}");
    println!(
        "kernel-shape: {} ({n} assertions)",
        if ok { "PASS" } else { "FAIL" }
    );
    i32::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotations_parse() {
        assert_eq!(
            parse_ty("String -> Int"),
            Some(Ty::Fun(
                Box::new(Ty::Con("String".into(), vec![])),
                Box::new(Ty::Con("Int".into(), vec![]))
            ))
        );
        let t = parse_ty("(a -> b) -> List a -> Maybe ( Int, Sky.Core.Error.Error )").unwrap();
        let (ps, r) = spine(&t);
        assert_eq!(ps.len(), 2);
        assert!(has_fun(ps[0]));
        assert_eq!(shape(r, &BTreeSet::new()), "Maybe(Tuple(Int,Error))");
        assert_eq!(
            shape(
                &parse_ty("Task Error (Dict String a)").unwrap(),
                &BTreeSet::new()
            ),
            "Task(Error,Dict(String,Any))"
        );
    }

    #[test]
    fn erased_heads_are_all_any() {
        assert_eq!(
            erased_head("func String_length(s any) any {"),
            Some(("String_length".into(), 1))
        );
        assert_eq!(
            erased_head("func Dict_insert(k, v, d any) any {"),
            Some(("Dict_insert".into(), 3))
        );
        assert_eq!(erased_head("func String_lengthT(s string) int {"), None);
        assert_eq!(erased_head("func F(a any, b ...any) any {"), None);
    }
}
