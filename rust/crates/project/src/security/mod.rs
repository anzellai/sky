//! `sky check --security`: a source-level security analysis of the
//! type-checked program (docs/security/check-security.md).
//!
//! The project is loaded and type-checked as `sky check` does it
//! ([`crate::build::load_source_db`], [`ty::check_modules`]); a program with a
//! build error is refused. The analysis then reads the elaborated HIR of every
//! definition of the project's own modules, with the inferred type of every
//! expression and local ([`ty::TyDb::body_types_of`]).
//!
//! * A taint analysis ([`engine`]) follows untrusted data from its sources (an
//!   HTTP request record, a message payload the page fills in) to the
//!   dangerous calls of the stdlib ([`catalogue::SINKS`]), through
//!   definitions of the project with per-definition summaries computed to a
//!   fixed point. A value whose type cannot carry text (`Int`, `Bool`,
//!   `Float`, …) is clean, and so is the result of an effect.
//! * The text of a `Secret` (`Secret.reveal`) is followed to `Std.Log`.
//! * Hard-coded secrets ([`secrets`]): a literal made into a `Secret`, and
//!   literals with the shape of a well-known key or token.
//! * Suppression comments ([`suppress`]) with a required reason.

pub mod catalogue;
pub mod effects;
pub(crate) mod engine;
mod secrets;
mod suppress;

use base::ModuleId;
use hir::SkyDb;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use ty::TyDb;

pub use catalogue::{Catalogue, Rule, RULES};

/// A position in a source file: 1-based line, 1-based column in UTF-16 code
/// units (the SARIF default `columnKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

/// A region of one file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Loc {
    /// The file, relative to the project directory, with `/` separators.
    pub file: String,
    pub start: Pos,
    pub end: Pos,
}

/// One step of a flow, for SARIF `codeFlows`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub loc: Loc,
    pub message: String,
}

/// One finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub rule: &'static str,
    pub message: String,
    /// The primary location: the sink call, or the secret literal.
    pub loc: Loc,
    /// `Module.def` of the definition that holds the primary location.
    pub def: String,
    /// The source text at the primary location, whitespace folded. It feeds
    /// the stable fingerprint.
    pub sink_text: String,
    /// The source text of the source of the flow, whitespace folded (empty
    /// for a hard-coded secret).
    pub source_text: String,
    /// Source first, sink last. Empty for a finding with no flow.
    pub steps: Vec<Step>,
}

/// A finding that a suppression comment hides, with the comment's reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suppressed {
    pub finding: Finding,
    pub reason: String,
}

/// A suppression comment that does not count, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadSuppression {
    pub loc: Loc,
    pub problem: String,
}

/// What the analysis found.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Sorted by file, line, column, rule.
    pub findings: Vec<Finding>,
    pub suppressed: Vec<Suppressed>,
    pub bad_suppressions: Vec<BadSuppression>,
    /// The number of project modules and definitions analysed.
    pub modules: usize,
    pub definitions: usize,
    /// The time the taint analysis took (load and type-check not counted).
    pub analysis_time: std::time::Duration,
}

/// Load, type-check and analyse the project at `project_dir` with the shipped
/// catalogue.
pub fn analyse(repo_root: &Path, project_dir: &Path) -> Result<Report, String> {
    analyse_with(repo_root, project_dir, &Catalogue::default())
}

/// [`analyse`] with a given catalogue (the mutation test removes a rule).
pub fn analyse_with(
    repo_root: &Path,
    project_dir: &Path,
    cat: &Catalogue,
) -> Result<Report, String> {
    let (db, _entry, check_ids) = crate::build::load_source_db(repo_root, project_dir, None)?;
    let checked = ty::check_modules(&db, &check_ids);
    let errors = checked
        .diagnostics
        .iter()
        .filter(|d| crate::build::is_build_rejection(d))
        .count();
    if errors > 0 {
        return Err(format!(
            "the program does not type-check ({errors} error(s)). Run `sky check` and fix it \
             first: the security check reads the checked program."
        ));
    }
    let files = module_files(&db, project_dir, &check_ids);
    let texts: BTreeMap<ModuleId, String> = check_ids
        .iter()
        .map(|m| (*m, db.source_file(*m).text(&db).to_string()))
        .collect();
    let no_page = terminal_target(project_dir);
    Ok(run(&db, &check_ids, &texts, &files, cat, no_page))
}

/// The analysis over a loaded, checked program.
fn run(
    db: &dyn TyDb,
    project: &[ModuleId],
    texts: &BTreeMap<ModuleId, String>,
    files: &BTreeMap<ModuleId, String>,
    cat: &Catalogue,
    no_page: bool,
) -> Report {
    let src = Sources { texts, files };
    let started = std::time::Instant::now();
    let mut out = engine::Engine::new(db, project, &src, cat, no_page).run();
    let analysis_time = started.elapsed();
    if cat.hardcoded_secrets {
        out.findings.extend(secrets::scan(db, project, &src));
    }
    // One finding per rule and primary location: the first source in
    // source order.
    let mut findings = out.findings;
    findings.sort_by(|a, b| {
        let ka = (&a.loc, a.rule, a.steps.first().map(|s| &s.loc));
        let kb = (&b.loc, b.rule, b.steps.first().map(|s| &s.loc));
        ka.cmp(&kb)
    });
    findings.dedup_by(|b, a| a.rule == b.rule && a.loc == b.loc);
    let mut marks = suppress::read(project, &src);
    let mut report = Report {
        modules: project.len(),
        definitions: out.definitions,
        analysis_time,
        bad_suppressions: marks.bad.clone(),
        ..Report::default()
    };
    for f in findings {
        match marks.reason_for(&f) {
            Some(reason) => report.suppressed.push(Suppressed { finding: f, reason }),
            None => report.findings.push(f),
        }
    }
    report.bad_suppressions.extend(marks.unused());
    report.bad_suppressions.sort_by(|a, b| a.loc.cmp(&b.loc));
    report
}

/// The texts and file names of the project's modules.
pub(crate) struct Sources<'a> {
    texts: &'a BTreeMap<ModuleId, String>,
    files: &'a BTreeMap<ModuleId, String>,
}

impl Sources<'_> {
    pub(crate) fn text(&self, m: ModuleId) -> &str {
        self.texts.get(&m).map(String::as_str).unwrap_or("")
    }

    pub(crate) fn file(&self, m: ModuleId) -> String {
        self.files.get(&m).cloned().unwrap_or_default()
    }

    /// The region of the byte range `(a, b)` of module `m`.
    pub(crate) fn loc(&self, m: ModuleId, range: (u32, u32)) -> Loc {
        let text = self.text(m);
        let (a, b) = trimmed(text, range);
        Loc {
            file: self.file(m),
            start: pos_of(text, a),
            end: pos_of(text, b),
        }
    }

    /// The source text of `(a, b)` in `m`, whitespace folded.
    pub(crate) fn snippet(&self, m: ModuleId, range: (u32, u32)) -> String {
        let text = self.text(m);
        let (a, b) = trimmed(text, range);
        text.get(a..b)
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    }
}

/// `range` without the white space and comments at either end. A span of
/// the HIR starts after the previous token, so it can hold the line break and
/// indentation before the expression.
fn trimmed(text: &str, range: (u32, u32)) -> (usize, usize) {
    let (mut a, mut b) = (range.0 as usize, (range.1 as usize).min(text.len()));
    let Some(slice) = text.get(a..b) else {
        return (a, b);
    };
    let mut rest = slice;
    loop {
        let t = rest.trim_start();
        if let Some(c) = t.strip_prefix("--") {
            rest = c.split_once('\n').map(|x| x.1).unwrap_or("");
        } else {
            rest = t;
            break;
        }
    }
    if rest.is_empty() {
        return (a, b);
    }
    a = b - rest.len();
    b = a + rest.trim_end().len();
    (a, b)
}

/// The 1-based line and UTF-16 column of byte offset `at`.
fn pos_of(text: &str, at: usize) -> Pos {
    let at = at.min(text.len());
    let mut line = 1u32;
    let mut col = 1u32;
    for (i, c) in text.char_indices() {
        if i >= at {
            break;
        }
        if c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += c.len_utf16() as u32;
        }
    }
    Pos { line, col }
}

/// The file of each project module, relative to the project directory. A
/// module's name comes from its header, not its path, so the file is found by
/// its text.
fn module_files(
    db: &skydb::SkyDatabase,
    project_dir: &Path,
    ids: &[ModuleId],
) -> BTreeMap<ModuleId, String> {
    let root = project_dir.join(crate::build::configured_source_root(project_dir));
    let mut paths: Vec<PathBuf> = Vec::new();
    collect(&root, &mut paths);
    paths.sort();
    let mut by_text: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for p in paths {
        if let Ok(t) = std::fs::read_to_string(&p) {
            by_text.entry(t).or_default().push(p);
        }
    }
    let mut out = BTreeMap::new();
    for m in ids {
        let text = db.source_file(*m).text(db);
        let rel = by_text
            .get_mut(text.as_str())
            .and_then(|v| {
                if v.is_empty() {
                    None
                } else {
                    Some(v.remove(0))
                }
            })
            .map(|p| relative(project_dir, &p))
            .unwrap_or_else(|| format!("{}.sky", db.module_name(*m).replace('.', "/")));
        out.insert(*m, rel);
    }
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            collect(&p, out);
        } else if p.extension().is_some_and(|x| x == "sky") {
            out.push(p);
        }
    }
}

fn relative(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The project builds for a terminal (`[app] target = "terminal…"` in
/// `sky.toml`): it has no page, so no value is one the page sends.
fn terminal_target(project_dir: &Path) -> bool {
    let Ok(toml) = std::fs::read_to_string(project_dir.join("sky.toml")) else {
        return false;
    };
    let mut in_app = false;
    for line in toml.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_app = line == "[app]";
            continue;
        }
        if !in_app {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == "target" {
                let v = v.trim().trim_matches(['"', '\'']);
                return v == "terminal" || v.starts_with("terminal:");
            }
        }
    }
    false
}
