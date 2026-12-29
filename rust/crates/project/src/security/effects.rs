//! Which stdlib functions reach the file system, a child process or the
//! network. The catalogue test (`tests/security_rules.rs`) reads this list:
//! every such function that takes a `String` must be a sink, a sanitiser or
//! listed as safe on purpose with its reason. A new stdlib function of that
//! kind then fails the test until someone classes it.
//!
//! Two levels:
//!
//! * **The Go runtime.** A kernel (`Ffi.kernel "Audit_verifyFile"`) reaches an
//!   effect when it is of a file, process or network family (`File_…`,
//!   `Process_…`, `Http_…`), or when its Go body, or a helper it calls (two
//!   levels down), calls an `os` file function, `exec.Command` or opens a
//!   network connection. The Go source of `runtime-go/rt` is read as text. A
//!   helper that many functions call is shared and is not followed.
//! * **The Sky stdlib.** A stdlib function reaches an effect when its body
//!   references a kernel or another stdlib function that does (followed to a
//!   fixed point), such as `Google.keyFileAt`, which calls
//!   `File.readFileLimit`.

use base::{DefId, ModuleId};
use hir::{Body, Expr, Res, SkyDb};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use ty::{Ty, TyDb};

/// One exposed stdlib function that reaches an effect.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StdlibEffect {
    pub module: String,
    pub name: String,
    /// `file`, `exec`, `net` or `db`.
    pub effects: BTreeSet<&'static str>,
    /// A parameter is a `String` or a `Maybe String`.
    pub string_param: bool,
}

/// The Go calls that make a function effectful, by effect.
const GO_EFFECTS: &[(&str, &[&str])] = &[
    (
        "file",
        &[
            "os.Open(",
            "os.OpenFile(",
            "os.ReadFile(",
            "os.WriteFile(",
            "os.Create(",
            "os.Remove(",
            "os.RemoveAll(",
            "os.Rename(",
            "os.Mkdir(",
            "os.MkdirAll(",
            "os.ReadDir(",
            "os.Stat(",
            "os.Lstat(",
            "os.Chmod(",
            "os.Symlink(",
            "os.Readlink(",
            "os.CreateTemp(",
            "os.MkdirTemp(",
            "filepath.Walk(",
            "filepath.WalkDir(",
            "os.Link(",
        ],
    ),
    ("exec", &["exec.Command(", "exec.CommandContext("]),
    (
        "net",
        &[
            "http.NewRequest(",
            "http.NewRequestWithContext(",
            "http.Get(",
            "http.Post(",
            "net.Dial(",
            "net.DialTimeout(",
            ".DialContext(",
            "tls.Dial(",
            "smtp.SendMail(",
            "smtp.Dial(",
            "websocket.Dial(",
            "net.Listen(",
        ],
    ),
    (
        "db",
        &[
            "sql.Open(",
            "sql.OpenDB(",
            "redis.NewClient(",
            "redis.NewClusterClient(",
            "pgxpool.New(",
        ],
    ),
];

/// The Go functions of `runtime-go/rt` (not tests): name → body text. A
/// method is keyed by its name too, and same names join their bodies.
fn go_functions(repo_root: &Path) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let rt = repo_root.join("runtime-go/rt");
    read_go_dir(&rt, "", &mut out);
    // A subpackage's functions are keyed `pkg.Name`, as the rt code calls
    // them.
    if let Ok(rd) = std::fs::read_dir(&rt) {
        let mut dirs: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for d in dirs {
            let pkg = d
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            read_go_dir(&d, &format!("{pkg}."), &mut out);
        }
    }
    out
}

fn read_go_dir(dir: &Path, prefix: &str, out: &mut HashMap<String, String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    for p in files {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !name.ends_with(".go") || name.ends_with("_test.go") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        for part in text.split("\nfunc ").skip(1) {
            let rest = part.trim_start();
            // `(r *T) Name(` for a method.
            let rest = if rest.starts_with('(') {
                rest.find(')')
                    .map(|i| rest[i + 1..].trim_start())
                    .unwrap_or(rest)
            } else {
                rest
            };
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !ident.is_empty() {
                out.entry(format!("{prefix}{ident}"))
                    .or_default()
                    .push_str(part);
            }
        }
    }
}

fn direct_effects(body: &str) -> BTreeSet<&'static str> {
    GO_EFFECTS
        .iter()
        .filter(|(_, pats)| pats.iter().any(|p| body.contains(p)))
        .map(|(e, _)| *e)
        .collect()
}

/// Kernel families whose every function works on files, processes or the
/// network, by the prefix of the Go name (`File_readFile`).
const EFFECT_FAMILIES: &[(&str, &str)] = &[
    ("File_", "file"),
    ("Process_", "exec"),
    ("Subprocess_", "exec"),
    ("Http_", "net"),
    ("HttpStream_", "net"),
    ("WebSocket_", "net"),
];

/// The effects of Go kernel `name`: its family, and the effectful Go calls
/// in its own body (with the closure it returns) and in the helpers it calls,
/// two levels down. A helper that many functions call (a logger, a recorder,
/// an error wrapper) is shared and is not followed: following every shared
/// helper with an effect flags most of the stdlib (a panic logger writes a
/// file). The shared helpers whose job is an effect are followed by name.
fn kernel_effects(go: &GoIndex, name: &str) -> BTreeSet<&'static str> {
    let mut e: BTreeSet<&'static str> = EFFECT_FAMILIES
        .iter()
        .filter(|(p, _)| name.starts_with(p))
        .map(|(_, e)| *e)
        .collect();
    let mut todo = vec![(name.to_string(), 0usize)];
    let mut seen = BTreeSet::new();
    while let Some((f, depth)) = todo.pop() {
        if !seen.insert(f.clone()) {
            continue;
        }
        let Some(body) = go.bodies.get(&f) else {
            continue;
        };
        e.extend(direct_effects(body));
        if depth < 2 {
            for c in callees(body) {
                // A shared helper is cut, except the ones whose job is a file
                // or network effect (EFFECT_HELPERS).
                let shared = go.fan_in.get(&c).copied().unwrap_or(0) > SHARED_FAN_IN;
                if !shared || EFFECT_HELPERS.contains(&c.as_str()) {
                    todo.push((c, depth + 1));
                }
            }
        }
    }
    e
}

/// Shared Go helpers whose job is a file, process or network effect, so a
/// kernel that calls one reaches it.
const EFFECT_HELPERS: &[&str] = &["aiFileSha256", "aiWriteFileAtomic", "fileExists"];

/// A Go function called from more than this many functions is a shared
/// helper.
const SHARED_FAN_IN: usize = 6;

/// The Go functions and how many functions call each.
pub(crate) struct GoIndex {
    bodies: HashMap<String, String>,
    fan_in: HashMap<String, usize>,
}

impl GoIndex {
    fn new(repo_root: &Path) -> GoIndex {
        let bodies = go_functions(repo_root);
        let mut fan_in: HashMap<String, usize> = HashMap::new();
        for (name, body) in &bodies {
            for c in callees(body) {
                if &c != name && bodies.contains_key(&c) {
                    *fan_in.entry(c).or_default() += 1;
                }
            }
        }
        GoIndex { bodies, fan_in }
    }

    fn contains(&self, name: &str) -> bool {
        self.bodies.contains_key(name)
    }
}

/// The identifiers called in `body` (`name(`), not method calls.
fn callees(body: &str) -> BTreeSet<String> {
    let b = body.as_bytes();
    let mut out = BTreeSet::new();
    for i in 0..b.len() {
        if b[i] != b'(' {
            continue;
        }
        let mut j = i;
        while j > 0 && (b[j - 1].is_ascii_alphanumeric() || b[j - 1] == b'_') {
            j -= 1;
        }
        if j == i {
            continue;
        }
        if j == 0 || b[j - 1] != b'.' {
            out.insert(body[j..i].to_string());
        } else {
            // `pkg.Name(`: a call into a subpackage of rt, kept as `pkg.Name`
            // (a method call `x.Name(` matches no key).
            let mut k = j - 1;
            while k > 0 && (b[k - 1].is_ascii_alphanumeric() || b[k - 1] == b'_') {
                k -= 1;
            }
            if k < j - 1 {
                out.insert(body[k..i].to_string());
            }
        }
    }
    out
}

/// The names a module exposes, from its header (`None` for `exposing (..)`).
fn exposed(text: &str) -> Option<BTreeSet<String>> {
    let header = text
        .match_indices("module ")
        .find(|(i, _)| *i == 0 || text.as_bytes()[i - 1] == b'\n')?
        .0;
    let start = header + text[header..].find("exposing")?;
    let open = start + text[start..].find('(')?;
    let mut depth = 0;
    let mut end = open;
    for (i, c) in text[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = open + i;
                    break;
                }
            }
            _ => {}
        }
    }
    let list = &text[open + 1..end];
    if list.trim() == ".." {
        return None;
    }
    Some(
        list.split(',')
            .map(|s| s.trim().split(['(', ' ']).next().unwrap_or("").to_string())
            .filter(|s| s.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
            .collect(),
    )
}

/// `X` when `name` is defined as `name =` then `Ffi.kernel "X"` in `text`.
fn bound_kernel(text: &str, name: &str) -> Option<String> {
    let head = format!("\n{name} =");
    let mut from = 0;
    while let Some(i) = text[from..].find(&head) {
        let at = from + i + head.len();
        let rest = text[at..].trim_start();
        if let Some(r) = rest.strip_prefix("Ffi.kernel \"") {
            return r.split('"').next().map(str::to_string);
        }
        from = at;
    }
    None
}

/// Whether the annotation `name : …` in `text` has a `String` parameter.
fn annotation_takes_text(text: &str, name: &str) -> bool {
    let head = format!("\n{name} :");
    let Some(i) = text.find(&head) else {
        return false;
    };
    let rest = &text[i + head.len()..];
    let end = rest.find(&format!("\n{name}")).unwrap_or(rest.len());
    let sig = &rest[..end];
    let mut depth = 0i32;
    let mut parts = vec![String::new()];
    let b: Vec<char> = sig.chars().collect();
    let mut k = 0;
    while k < b.len() {
        match b[k] {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth -= 1,
            '-' if depth == 0 && b.get(k + 1) == Some(&'>') => {
                parts.push(String::new());
                k += 2;
                continue;
            }
            _ => {}
        }
        parts.last_mut().expect("one part").push(b[k]);
        k += 1;
    }
    parts.pop();
    parts.iter().any(|p| {
        let words: Vec<&str> = p
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        matches!(words.as_slice(), ["String"] | ["Maybe", "String"])
    })
}

fn is_text(t: &Ty) -> bool {
    match t {
        Ty::App(n, args) => match n.as_str().rsplit('.').next().unwrap_or("") {
            "String" => true,
            "Maybe" => args.iter().any(is_text),
            _ => false,
        },
        _ => false,
    }
}

fn string_param(sig: &Ty) -> bool {
    let mut t = sig;
    while let Ty::Fun(a, b) = t {
        if is_text(a) {
            return true;
        }
        t = b;
    }
    false
}

/// Every exposed stdlib function that reaches an effect. The project at
/// `project_dir` only gives the loader a program; its own code is not read.
pub fn stdlib_effects(repo_root: &Path, project_dir: &Path) -> Result<Vec<StdlibEffect>, String> {
    let (db, _entry, check_ids) = crate::build::load_source_db(repo_root, project_dir, None)?;
    let _ = ty::check_modules(&db, &check_ids);
    let go = GoIndex::new(repo_root);
    // The stdlib modules: every loaded module named Std.* or Sky.*.
    let modules: Vec<ModuleId> = db
        .module_ids()
        .into_iter()
        .filter(|m| {
            let name = db.module_name(*m);
            (name.starts_with("Std.") || name.starts_with("Sky.")) && !check_ids.contains(m)
        })
        .collect();
    let mut defs: Vec<(ModuleId, DefId, String)> = Vec::new();
    for m in &modules {
        for td in &db.resolve(*m).top_defs {
            defs.push((*m, td.def, td.name.as_str().to_string()));
        }
    }
    defs.sort();
    defs.dedup();
    let mut eff: BTreeMap<DefId, BTreeSet<&'static str>> = BTreeMap::new();
    // Kernel references first, then stdlib references to a fixed point.
    let mut refs: BTreeMap<DefId, BTreeSet<DefId>> = BTreeMap::new();
    // A definition that is only `Ffi.kernel "X"` keeps no HIR body (the
    // resolver binds its references to the kernel), so its kernel is read
    // from the source text.
    let mut texts: HashMap<ModuleId, String> = HashMap::new();
    for (m, d, name) in &defs {
        let text = texts
            .entry(*m)
            .or_insert_with(|| db.source_file(*m).text(&db).to_string());
        if let Some(k) = bound_kernel(text, name) {
            eff.entry(*d).or_default().extend(kernel_effects(&go, &k));
        }
    }
    for (m, d, _) in &defs {
        let Some(body) = db.elaborated_body_of(*m, *d) else {
            continue;
        };
        let body: &Body = &body;
        let Some(root) = body.root else { continue };
        let mut own = BTreeSet::new();
        let mut uses = BTreeSet::new();
        super::engine::walk(body, root, &mut |e| match &body.exprs[e] {
            Expr::Var(Res::Kernel { module, func }) => {
                own.extend(kernel_effects(
                    &go,
                    &format!("{}_{}", module.as_str(), func.as_str()),
                ));
            }
            Expr::Var(Res::Def(r)) => {
                uses.insert(*r);
            }
            // `Ffi.kernel "Audit_verifyFile"`.
            Expr::Str(s) if go.contains(s.as_ref()) => {
                own.extend(kernel_effects(&go, s));
            }
            _ => {}
        });
        eff.entry(*d).or_default().extend(own);
        refs.insert(*d, uses);
    }
    loop {
        let mut changed = false;
        for (d, uses) in &refs {
            let mut add = BTreeSet::new();
            for u in uses {
                if let Some(e) = eff.get(u) {
                    add.extend(e.iter().copied());
                }
            }
            let cur = eff.entry(*d).or_default();
            let before = cur.len();
            cur.extend(add);
            changed |= cur.len() != before;
        }
        if !changed {
            break;
        }
    }
    let mut out = Vec::new();
    let mut exposures: HashMap<ModuleId, Option<BTreeSet<String>>> = HashMap::new();
    for (m, d, name) in &defs {
        let e = eff.get(d).cloned().unwrap_or_default();
        if e.is_empty() || name.ends_with('_') {
            continue;
        }
        let ex = exposures
            .entry(*m)
            .or_insert_with(|| exposed(db.source_file(*m).text(&db)));
        if ex.as_ref().is_some_and(|names| !names.contains(name)) {
            continue;
        }
        // A kernel-bound definition has no inferred signature to read, so its
        // annotation is read from the text too.
        let sig = db.body_types_of(*m, *d).signature();
        let text = texts.get(m).map(String::as_str).unwrap_or("");
        let takes_text =
            sig.as_ref().is_some_and(string_param) || annotation_takes_text(text, name);
        out.push(StdlibEffect {
            module: db.module_name(*m).to_string(),
            name: name.clone(),
            effects: e,
            string_param: takes_text,
        });
    }
    out.sort();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_go_calls_and_callees() {
        assert_eq!(
            direct_effects("x := os.ReadFile(p)"),
            ["file"].into_iter().collect()
        );
        assert!(direct_effects("strings.Repeat(a, 2)").is_empty());
        assert_eq!(
            exposed("module M exposing (a, b, T(..))\n"),
            Some(["a".to_string(), "b".to_string()].into_iter().collect())
        );
        assert_eq!(exposed("module M exposing (..)\n"), None);
        assert!(annotation_takes_text(
            "\nread : String -> Task Error String\nread =",
            "read"
        ));
        assert!(!annotation_takes_text(
            "\nf : Int -> (String -> a) -> a\nf =",
            "f"
        ));
        assert_eq!(
            bound_kernel(
                "x\nreadFile =\n    Ffi.kernel \"File_readFile\"\n",
                "readFile"
            ),
            Some("File_readFile".to_string())
        );
    }
}
