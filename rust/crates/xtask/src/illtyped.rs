//! `xtask illtyped` — the ILL-TYPED generator gate (v0.33.0 P15b).
//!
//! `xtask welltyped` proves the checker is COMPLETE on a stream of generated
//! programs: every well-typed program is accepted. This gate proves the other
//! half on the same stream. For program `i` it:
//!
//!   1. builds the well-typed program `i` with the welltyped generator (the
//!      same seed, so the same text),
//!   2. checks it IN PROCESS (`ty::reject_corpus::evaluate_modules`, the one
//!      rejection criterion the reject corpus uses) and asserts it is ACCEPTED
//!      (the control: without it a rejection below could be the program's own
//!      fault, not the mutation's),
//!   3. applies ONE by-construction ill-typed mutation, chosen by `i` from
//!      [`Mutant::ALL`], that names the program's own helpers, record types and
//!      constructors where it has them, and
//!   4. asserts the mutant is REJECTED with the diagnostic code that mutation
//!      must produce, and with no parse error (a mutation that broke the syntax
//!      proves nothing about the checker).
//!
//! Two assertions per program. Generation is deterministic (checked: each
//! program and its mutant are built twice and compared), and the run is bounded
//! by `count`. The harness registers it twice: a small fixed `count` per change
//! (`illtyped`, T1) and a large fixed `count` for the nightly and the release
//! (`illtyped-deep`, T3).

use crate::welltyped_gate::{paren_if_app, prog_seed, Gen, Ty};
use std::path::Path;
use std::time::Instant;

/// The mutation classes. Program `i` gets `ALL[i % ALL.len()]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mutant {
    /// A literal of another scalar type in a monomorphic slot (a helper's
    /// parameter, else an annotated value).
    WrongLiteral,
    /// A helper applied to one argument more than its arity.
    WrongArity,
    /// A record literal at a closed record type that omits a field.
    MissingField,
    /// A rigid type variable that would have to equal a concrete type.
    RigidEscape,
    /// A constructor applied to an argument of the wrong type.
    WrongCtorArg,
    /// `==` on two functions.
    FunctionEq,
    /// `==` on two `Secret`s.
    SecretEq,
}

impl Mutant {
    pub(crate) const ALL: [Mutant; 7] = [
        Mutant::WrongLiteral,
        Mutant::WrongArity,
        Mutant::MissingField,
        Mutant::RigidEscape,
        Mutant::WrongCtorArg,
        Mutant::FunctionEq,
        Mutant::SecretEq,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Mutant::WrongLiteral => "wrong-literal",
            Mutant::WrongArity => "wrong-arity",
            Mutant::MissingField => "missing-field",
            Mutant::RigidEscape => "rigid-escape",
            Mutant::WrongCtorArg => "wrong-ctor-arg",
            Mutant::FunctionEq => "function-eq",
            Mutant::SecretEq => "secret-eq",
        }
    }

    /// The code the rejection must carry (the AT-LEAST rule of the reject
    /// corpus: other codes may appear beside it).
    pub(crate) fn code(self) -> &'static str {
        match self {
            Mutant::WrongArity => "E2007",
            Mutant::FunctionEq | Mutant::SecretEq => "E2018",
            _ => "E2001",
        }
    }
}

/// The name every mutation declares. The generator never writes it.
const PROBE: &str = "illtypedProbe";

/// A literal whose type is NOT `t` (a scalar), for a monomorphic `t` slot.
fn wrong_literal(t: &Ty) -> &'static str {
    match t {
        Ty::Str => "1",
        Ty::Int | Ty::Float | Ty::Bool => "\"s0\"",
        // Any non-String slot rejects a String literal; a String slot is
        // handled above.
        _ => "\"s0\"",
    }
}

fn is_scalar(t: &Ty) -> bool {
    matches!(t, Ty::Int | Ty::Float | Ty::Str | Ty::Bool)
}

/// One well-typed argument per parameter, with parameter `bad` (if any)
/// replaced by `bad_src`.
fn args_for(g: &mut Gen, params: &[Ty], bad: Option<(usize, &str)>) -> Vec<String> {
    params
        .iter()
        .enumerate()
        .map(|(k, pt)| match bad {
            Some((b, src)) if b == k => src.to_string(),
            _ => paren_if_app(&g.gen_expr(pt, 1, &[])),
        })
        .collect()
}

fn apply(head: &str, args: &[String]) -> String {
    if args.is_empty() {
        head.to_string()
    } else {
        format!("{head} {}", args.join(" "))
    }
}

/// The program text with the mutation appended (and, for `SecretEq`, the
/// import it needs). `g` is the generator that built `program`, so its ADTs
/// and helpers are the program's own.
pub(crate) fn mutate(g: &mut Gen, program: &str, m: Mutant) -> String {
    let helpers = g.helpers.clone();
    let adts = g.adts.clone();
    let decl = match m {
        Mutant::WrongLiteral => {
            let site = helpers
                .iter()
                .find_map(|h| h.params.iter().position(is_scalar).map(|k| (h, k)));
            match site {
                Some((h, k)) => {
                    let lit = wrong_literal(&h.params[k]);
                    let args = args_for(g, &h.params, Some((k, lit)));
                    format!("{PROBE} =\n    {}\n", apply(&h.name, &args))
                }
                None => format!("{PROBE} : Int\n{PROBE} =\n    \"s0\"\n"),
            }
        }
        Mutant::WrongArity => match helpers.iter().find(|h| !h.params.is_empty()) {
            Some(h) => {
                let mut args = args_for(g, &h.params, None);
                args.push("0".to_string());
                format!("{PROBE} =\n    {}\n", apply(&h.name, &args))
            }
            None => format!(
                "illtypedPair : Int -> Int -> Int\nilltypedPair x y =\n    x + y\n\n\
                 {PROBE} =\n    illtypedPair 1 2 3\n"
            ),
        },
        Mutant::MissingField => {
            // A record type of the program with at least two fields, else a
            // fixed one.
            let rec = helpers
                .iter()
                .flat_map(|h| h.params.iter().chain(std::iter::once(&h.ret)))
                .find(|t| matches!(t, Ty::Record(fs) if fs.len() >= 2))
                .cloned()
                .unwrap_or_else(|| {
                    Ty::Record(vec![("f0".into(), Ty::Int), ("f1".into(), Ty::Str)])
                });
            let Ty::Record(fs) = &rec else { unreachable!() };
            let kept: Vec<String> = fs[..fs.len() - 1]
                .iter()
                .map(|(n, t)| format!("{n} = {}", paren_if_app(&g.gen_expr(t, 1, &[]))))
                .collect();
            format!(
                "{PROBE} : {}\n{PROBE} =\n    {{ {} }}\n",
                rec.render(),
                kept.join(", ")
            )
        }
        Mutant::RigidEscape => {
            let t = helpers.first().map(|h| h.ret.clone()).unwrap_or(Ty::Int);
            format!("{PROBE} : a -> {}\n{PROBE} x =\n    x\n", t.render())
        }
        Mutant::WrongCtorArg => {
            let site = adts.iter().find_map(|a| {
                a.ctors
                    .iter()
                    .find(|(_, args)| !args.is_empty())
                    .map(|(c, args)| (c.clone(), args.clone()))
            });
            match site {
                Some((c, params)) => {
                    let lit = wrong_literal(&params[0]);
                    let args = args_for(g, &params, Some((0, lit)));
                    format!("{PROBE} =\n    {}\n", apply(&c, &args))
                }
                None => format!(
                    "type IlltypedBox\n    = IlltypedBox Int\n\n\
                     {PROBE} =\n    IlltypedBox \"s0\"\n"
                ),
            }
        }
        Mutant::FunctionEq => match helpers.iter().find(|h| !h.params.is_empty()) {
            Some(h) => format!("{PROBE} =\n    {} == {}\n", h.name, h.name),
            None => format!("{PROBE} =\n    (\\x -> x + 1) == (\\y -> y * 2)\n"),
        },
        Mutant::SecretEq => {
            let other = paren_if_app(&g.gen_str(1, &[]));
            format!("{PROBE} =\n    Secret.fromString \"s1\" == Secret.fromString {other}\n")
        }
    };
    let mut text = program.to_string();
    if m == Mutant::SecretEq {
        let anchor = "import Sky.Core.Prelude exposing (..)\n";
        text = text.replacen(
            anchor,
            &format!("{anchor}import Sky.Core.Secret as Secret\n"),
            1,
        );
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push('\n');
    text.push_str(&decl);
    text
}

/// Program `i` and its mutant, a pure function of `i`.
pub(crate) fn case(i: usize) -> (String, Mutant, String) {
    let mut g = Gen::new(prog_seed(i));
    let program = g.gen_program();
    let m = Mutant::ALL[i % Mutant::ALL.len()];
    let mutant = mutate(&mut g, &program, m);
    (program, m, mutant)
}

/// What one run found.
pub(crate) struct Outcome {
    pub(crate) assertions: u64,
    pub(crate) failures: Vec<String>,
    pub(crate) per_class: Vec<(Mutant, usize)>,
}

/// What one program's two checks found.
struct CaseOut {
    assertions: u64,
    failure: Option<String>,
    class_hit: Option<Mutant>,
}

/// Check program `i` and its mutant against `stdlib`.
fn check_case(i: usize, stdlib: &[(String, syntax::Parse)]) -> CaseOut {
    let (program, m, mutant) = case(i);
    // Determinism: the same index builds the same text.
    let (p2, _, m2) = case(i);
    if p2 != program || m2 != mutant {
        return CaseOut {
            assertions: 0,
            failure: Some(format!("#{i}: generator is not deterministic")),
            class_hit: None,
        };
    }
    let label = format!("illtyped-{i}");
    let control = ty::reject_corpus::evaluate_modules(&label, &[(String::new(), program)], stdlib);
    if control.rejected() {
        return CaseOut {
            assertions: 1,
            failure: Some(format!(
                "#{i} ({}): the well-typed control is REJECTED: {}",
                m.label(),
                control.first_msg
            )),
            class_hit: None,
        };
    }
    let v = ty::reject_corpus::evaluate_modules(&label, &[(String::new(), mutant)], stdlib);
    let failure = if v.parse_errors > 0 {
        Some(format!(
            "#{i} ({}): the mutant does not parse: {}",
            m.label(),
            v.first_msg
        ))
    } else if !v.rejected() {
        Some(format!(
            "#{i} ({}): the ill-typed mutant is ACCEPTED (expected [{}])",
            m.label(),
            m.code()
        ))
    } else if !v.observed_codes.iter().any(|c| c == m.code()) {
        Some(format!(
            "#{i} ({}): rejected with {:?}, expected [{}]: {}",
            m.label(),
            v.observed_codes,
            m.code(),
            v.first_msg
        ))
    } else {
        None
    };
    CaseOut {
        assertions: 2,
        class_hit: if failure.is_none() { Some(m) } else { None },
        failure,
    }
}

/// Run `count` programs. Every failure is one line naming the program index,
/// the class and what went wrong. The programs are checked on several threads
/// (each with its own parsed stdlib), and the results are put back in index
/// order, so the report is the same on any number of threads.
///
/// `stop_at_first_failure`: a falsifier's MUTATED run (`harness::mutated_run`)
/// only has to show the gate goes red, so it stops taking new programs once
/// one has failed. A baseline never sets it: it checks every program and must
/// report the exact assertion count.
pub(crate) fn run_cases(root: &Path, count: usize) -> Result<Outcome, String> {
    run_cases_with(root, count, crate::harness::mutated_run())
}

pub(crate) fn run_cases_with(
    root: &Path,
    count: usize,
    stop_at_first_failure: bool,
) -> Result<Outcome, String> {
    let stdlib = ty::reject_corpus::load_stdlib(root);
    if stdlib.is_empty() {
        return Err(format!(
            "illtyped: no stdlib modules under {}/sky-stdlib",
            root.display()
        ));
    }
    drop(stdlib);
    let results = crate::par::run_indexed(
        count,
        || ty::reject_corpus::load_stdlib(root),
        |stdlib, i| check_case(i, stdlib),
        |r| stop_at_first_failure && r.failure.is_some(),
    );
    let mut out = Outcome {
        assertions: 0,
        failures: Vec::new(),
        per_class: Mutant::ALL.iter().map(|m| (*m, 0)).collect(),
    };
    for (_, r) in results {
        out.assertions += r.assertions;
        if let Some(f) = r.failure {
            out.failures.push(f);
        }
        if let Some(m) = r.class_hit {
            if let Some(slot) = out.per_class.iter_mut().find(|(k, _)| *k == m) {
                slot.1 += 1;
            }
        }
    }
    if stop_at_first_failure && !out.failures.is_empty() {
        out.failures.push(
            "stopped at the first failing program: a mutated falsifier run only has to go red"
                .into(),
        );
    }
    Ok(out)
}

pub fn run(args: &[String], root: &Path) -> i32 {
    let count: usize = args
        .iter()
        .find_map(|a| a.strip_prefix("--count="))
        .and_then(|s| s.parse().ok())
        .unwrap_or(70);
    if let Some(i) = args
        .iter()
        .find_map(|a| a.strip_prefix("--emit="))
        .and_then(|s| s.parse::<usize>().ok())
    {
        let (program, m, mutant) = case(i);
        println!("===== program #{i} =====\n{program}");
        println!(
            "===== mutant #{i} ({}, expect [{}]) =====\n{mutant}",
            m.label(),
            m.code()
        );
        return 0;
    }
    let start = Instant::now();
    let out = match run_cases(root, count) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!(
        "illtyped: {count} programs, {} assertions in {:.1}s",
        out.assertions,
        start.elapsed().as_secs_f64()
    );
    for (m, n) in &out.per_class {
        println!("  {:<16} rejected with [{}]: {n}", m.label(), m.code());
    }
    if out.failures.is_empty() {
        println!("ILLTYPED GATE: PASS");
        0
    } else {
        for f in &out.failures {
            println!("  FAIL {f}");
        }
        println!("ILLTYPED GATE: FAIL ({} finding(s))", out.failures.len());
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The threaded run gives the verdicts and counts of checking each program
    /// in order: the assertion count of a full run is two per program.
    #[test]
    fn a_threaded_run_counts_two_assertions_per_program() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let out = run_cases_with(&root, 21, false).expect("stdlib loads");
        assert_eq!(out.assertions, 42, "{:?}", out.failures);
        assert!(out.failures.is_empty(), "{:?}", out.failures);
        let hits: usize = out.per_class.iter().map(|(_, n)| n).sum();
        assert_eq!(hits, 21);
    }

    #[test]
    fn every_class_is_reached_in_one_cycle() {
        let classes: Vec<Mutant> = (0..Mutant::ALL.len()).map(|i| case(i).1).collect();
        assert_eq!(classes, Mutant::ALL.to_vec());
    }

    #[test]
    fn the_mutation_only_appends() {
        for i in 0..21 {
            let (program, m, mutant) = case(i);
            if m == Mutant::SecretEq {
                assert!(mutant.contains("import Sky.Core.Secret as Secret\n"));
            } else {
                assert!(mutant.starts_with(&program), "#{i} rewrote the program");
            }
            assert!(mutant.contains(PROBE), "#{i} declares no probe");
        }
    }
}
