//! The time budget of `sky check --security` (anzellai/sky#567). A generated
//! program of about 1,500 and about 7,000 definitions, in a chain of modules:
//! helper chains that call the next definition, mutual recursion, tuples,
//! records, a `case` over a message type, local functions that call each
//! other four times a level (1,024 calls of the innermost when each call is
//! followed on its own), and request handlers (one in ten reaches file
//! sinks). The taint analysis (load and type-check not counted) must finish
//! inside its budget, and the sinks must still be found.
//!
//! The budgets hold the analysis to close to linear growth. The v0.35.6
//! analysis (a pass over the whole program until no summary changed, and
//! each local function call followed again) took 12 s for the smaller
//! program on the machine where this analysis takes 0.3 s.

use project::security;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

/// Definitions per unit of the generator.
const PER_UNIT: usize = 10;
/// Units per module.
const UNITS: usize = 25;

/// One generated module, `Gen{i}`. Unit `n` of it has the definitions
/// `s`, `t`, `p`, `r`, `e`, `o`, `u`, `v`, `w` and `h`.
fn module(i: usize) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "module Gen{i} exposing (..)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Sky.Core.String as String\n\
         import Sky.Core.Tuple as Tuple\n\
         import Sky.Core.File as File\n\
         import Sky.Core.Error exposing (Error)\n\
         import Sky.Http.Server as Server\n"
    );
    if i > 0 {
        let _ = writeln!(s, "import Gen{} as Prev", i - 1);
    }
    s.push_str("\n\ntype Msg\n");
    for n in 0..UNITS {
        let sep = if n == 0 { "=" } else { "|" };
        let _ = writeln!(s, "    {sep} M{n} String");
    }
    s.push_str("\n\nstep : Msg -> String -> String\nstep msg acc =\n    case msg of\n");
    for n in 0..UNITS {
        let _ = writeln!(s, "        M{n} x ->\n            s{n} (acc ++ x)\n");
    }
    for n in 0..UNITS {
        // Each chain calls the NEXT definition, so a summary reaches the
        // start of the chain only after one analysis per step: a pass over
        // the whole program per step, before the worklist.
        let next = if n + 1 < UNITS {
            format!("s{}", n + 1)
        } else if i > 0 {
            "Prev.s0".to_string()
        } else {
            "identity".to_string()
        };
        let read = if n + 1 < UNITS {
            format!("t{} (x ++ \"t\")", n + 1)
        } else {
            "File.readFile x".to_string()
        };
        let arg = if n % 10 == 0 {
            "v.name"
        } else {
            "\"/srv/fixed.txt\""
        };
        let _ = write!(
            s,
            r#"

s{n} : String -> String
s{n} x =
    if String.length x > 3 then
        x ++ "a"

    else
        {next} x


t{n} : String -> Task Error String
t{n} x =
    if String.length x > 300 then
        File.readFile x

    else
        {read}


p{n} : String -> ( String, String )
p{n} x =
    let
        ( a, b ) = ( s{n} x, "lit" )
        f y = y ++ a
        g y = f (f (f (f y)))
        k y = g (g (g (g y)))
        m y = k (k (k (k y)))
        q y = m (m (m (m y)))
        z y = q (q (q (q y)))
    in
    ( z b, a )


r{n} : String -> {{ name : String, path : String }}
r{n} x =
    {{ name = x, path = "/srv/" ++ Tuple.second (p{n} x) }}


e{n} : Int -> String -> String
e{n} k x =
    if k <= 0 then
        x

    else
        o{n} (k - 1) (x ++ "e")


o{n} : Int -> String -> String
o{n} k x =
    if k <= 0 then
        x

    else
        e{n} (k - 1) (step (M{n} x) x)


u{n} : Int -> String -> Task Error String
u{n} k x =
    if k > 0 then
        v{n} (k - 1) x

    else
        Task.succeed x


v{n} : Int -> String -> Task Error String
v{n} k x =
    if k > 0 then
        u{n} (k - 1) x

    else
        w{n} x


w{n} : String -> Task Error String
w{n} x =
    File.readFile x


h{n} : Server.Request -> Task Error Server.Response
h{n} req =
    let
        v = r{n} req.body
    in
    t{n} {arg}
        |> Task.andThen (\_ -> u{n} 2 {arg})
        |> Task.map (\t -> Server.text (o{n} 3 (t ++ v.path)))
"#
        );
    }
    s
}

fn program(modules: usize) -> (PathBuf, usize) {
    let dir = std::env::temp_dir().join(format!(
        "sky-security-scale-{modules}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"scale\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    let mut main = String::from(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Sky.Http.Server as Server\n",
    );
    for i in 0..modules {
        let _ = writeln!(main, "import Gen{i}");
        std::fs::write(dir.join("src").join(format!("Gen{i}.sky")), module(i)).unwrap();
    }
    main.push_str("\n\nmain =\n    Server.listen 8000\n");
    let mut first = true;
    for i in 0..modules {
        for n in 0..UNITS {
            let sep = if first { "[" } else { "," };
            first = false;
            let _ = writeln!(main, "        {sep} Server.get \"/{i}/{n}\" Gen{i}.h{n}");
        }
    }
    main.push_str("        ]\n");
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    // One `step` per module, the units, and `main`.
    (dir, modules * (UNITS * PER_UNIT + 1) + 1)
}

fn within_budget(modules: usize, budget: Duration) {
    let (dir, defs) = program(modules);
    let r = security::analyse(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    let r = r.unwrap_or_else(|e| panic!("the generated program does not load: {e}"));
    assert_eq!(r.definitions, defs, "the generated program changed size");
    // One handler in ten of each module gives request data to the `t`
    // chain, which reaches the file reads of every `t` of its module (the
    // last `t` has two).
    // The `u` and `v` recursion reaches its file read only through each
    // other, so its call path grows until it is cut.
    let sinks = r
        .findings
        .iter()
        .filter(|f| f.rule == "sky/path-traversal")
        .count();
    assert_eq!(
        sinks,
        modules * (UNITS + 1 + UNITS.div_ceil(10)),
        "{:#?}",
        r.findings
    );
    assert!(
        r.analysis_time <= budget,
        "{defs} definitions took {:?}, over the budget of {budget:?} (anzellai/sky#567)",
        r.analysis_time
    );
    eprintln!("{defs} definitions: {:?}", r.analysis_time);
}

#[test]
fn security_analysis_of_1500_definitions_is_within_budget() {
    within_budget(6, Duration::from_secs(5));
}

#[test]
fn security_analysis_of_7000_definitions_is_within_budget() {
    within_budget(28, Duration::from_secs(20));
}
