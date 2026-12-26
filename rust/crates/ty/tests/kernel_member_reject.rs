//! Resolve-time reject of an UNKNOWN qualified kernel member, and the positive
//! counterpart: a real member (`List.sortWith`) resolves — ambiently AND via
//! `exposing` — with a PRECISE type from its new `.sky` Def.
//!
//! Before this change, a qualified `Mod.fn` for ANY `fn` minted an unvalidated
//! `Res::Kernel` (a `fresh_flex` type, `rt.Mod_fn` lowering). If `rt.Mod_fn` did
//! not exist, the program passed `sky check` and failed `go build` with
//! `undefined: rt.Mod_fn` — caught only by the codegen ABI guard at `[E4005]`.
//! `hir::resolve::resolve_qual_var` now validates the member against
//! `hir::kernel::KERNEL_FUNCTIONS[Mod]` (a proven superset of the runtime, per
//! the `xtask kernel-members` gate) and emits `[E1001]` at NAME RESOLUTION.

use hir::{SkyDb, SourceDb};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        if !dir.pop() {
            panic!("could not locate repo root (no sky-stdlib ancestor)");
        }
    }
}

fn collect_sky(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let skip = p.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some("sky-out") | Some(".skycache") | Some(".skydeps")
            )
        });
        if skip {
            continue;
        }
        if p.is_dir() {
            collect_sky(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("sky") {
            out.push(p);
        }
    }
}

fn load_stdlib(root: &Path) -> Vec<(String, syntax::Parse)> {
    let mut files = Vec::new();
    collect_sky(&root.join("sky-stdlib"), &mut files);
    let mut out = Vec::new();
    for path in files {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let parse = syntax::parse(&src, base::FileId(0));
        let name = parse
            .tree()
            .module_header()
            .and_then(|h| h.name())
            .map(|n| n.text())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        out.push((name, parse));
    }
    out
}

/// Build stdlib + a single `Main` and return every error-severity diagnostic
/// code it produces.
fn error_codes(main_src: &str) -> Vec<String> {
    let root = repo_root();
    let stdlib = load_stdlib(&root);
    assert!(!stdlib.is_empty(), "stdlib failed to load");
    let mut db = SourceDb::new();
    for (n, parse) in &stdlib {
        db.add_module(n, parse.clone());
    }
    let mid = db.add_module("Main", syntax::parse(main_src, base::FileId(0)));
    ty::check_modules(&db, &[mid])
        .diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| d.code.0.clone())
        .collect()
}

fn type_errors(main_src: &str) -> usize {
    let root = repo_root();
    let stdlib = load_stdlib(&root);
    let mut db = SourceDb::new();
    for (n, parse) in &stdlib {
        db.add_module(n, parse.clone());
    }
    let mid = db.add_module("Main", syntax::parse(main_src, base::FileId(0)));
    ty::check_modules(&db, &[mid]).type_errors
}

const HEAD: &str = "module Main exposing (main)\n\
    import Sky.Core.Prelude exposing (..)\n\
    import Sky.Core.String as String\n\
    import Std.Log exposing (println)\n";

fn ambient(body: &str) -> String {
    format!("{HEAD}main =\n    {body}\n")
}

// ─────────────────────────────────────────────────────────────────────────────
// The reject — an unknown / phantom qualified kernel member is [E1001], not a
// downstream go-build failure.
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn unknown_member_list_sum_rejected_e1001() {
    let codes = error_codes(&ambient("println (String.fromInt (List.sum [ 1, 2, 3 ]))"));
    assert!(
        codes.iter().any(|c| c == "E1001"),
        "`List.sum` must be rejected at resolution with [E1001]; got {codes:?}"
    );
}

#[test]
fn unknown_member_basics_remainderby_rejected_e1001() {
    let codes = error_codes(&ambient(
        "println (String.fromInt (Basics.remainderBy 2 7))",
    ));
    assert!(
        codes.iter().any(|c| c == "E1001"),
        "`Basics.remainderBy` must be rejected with [E1001]; got {codes:?}"
    );
}

#[test]
fn phantom_member_list_parallelmap_rejected_e1001() {
    let codes = error_codes(&ambient(
        "println (String.fromInt (List.length (List.parallelMap (\\x -> x) [ 1, 2, 3 ])))",
    ));
    assert!(
        codes.iter().any(|c| c == "E1001"),
        "phantom `List.parallelMap` must be rejected with [E1001]; got {codes:?}"
    );
}

#[test]
fn phantom_member_io_readbytes_rejected_e1001() {
    let codes = error_codes(&ambient("println (Io.readBytes 10)"));
    assert!(
        codes.iter().any(|c| c == "E1001"),
        "phantom `Io.readBytes` must be rejected with [E1001]; got {codes:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// The positive counterpart — `List.sortWith` is a REAL member: it must NOT be
// rejected (ambient), and via `exposing` it resolves to the `.sky` Def with a
// PRECISE type `(a -> a -> Order) -> List a -> List a` (an `Int` comparator
// before v0.35.0).
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn sortwith_ambient_qualified_accepts() {
    // Ambient (no import) → the home's `.sky` Def (v0.35.0), MUST NOT be
    // rejected.
    let codes = error_codes(&ambient(
        "println (String.fromInt (List.length (List.sortWith (\\a b -> compare a b) [ 3, 1, 2 ])))",
    ));
    assert!(
        !codes.iter().any(|c| c == "E1001"),
        "`List.sortWith` is a real member and must NOT be rejected; got {codes:?}"
    );
}

#[test]
fn sortwith_via_exposing_accepts_and_is_precisely_typed() {
    // `exposing (sortWith)` → the `.sky` Def, precisely typed. A well-typed use
    // must ACCEPT …
    let ok = "module Main exposing (main)\n\
        import Sky.Core.Prelude exposing (..)\n\
        import Sky.Core.String as String\n\
        import Sky.Core.List exposing (sortWith)\n\
        import Std.Log exposing (println)\n\
        main =\n\
        \x20   println (String.fromInt (List.length (sortWith (\\a b -> compare a b) [ 3, 1, 2 ])))\n";
    assert_eq!(
        type_errors(ok),
        0,
        "well-typed `sortWith` via exposing must be accepted"
    );

    // … and a comparator that returns a String or an Int (not an Order) must
    // be REJECTED — proving the `.sky` signature's `-> Order` codomain is
    // load-bearing (a fresh_flex kernel ref would have accepted this).
    let bad = "module Main exposing (main)\n\
        import Sky.Core.Prelude exposing (..)\n\
        import Sky.Core.String as String\n\
        import Sky.Core.List exposing (sortWith)\n\
        import Std.Log exposing (println)\n\
        main =\n\
        \x20   println (String.fromInt (List.length (sortWith (\\a b -> \"x\") [ 3, 1, 2 ])))\n";
    assert!(
        type_errors(bad) > 0,
        "a String-returning comparator must be rejected by sortWith's precise `.sky` type"
    );
    let int_cmp = bad.replace("\"x\"", "a - b");
    assert!(int_cmp.contains("a - b"), "{int_cmp}");
    assert!(
        type_errors(&int_cmp) > 0,
        "an Int comparator (before v0.35.0) must be rejected by sortWith's `-> Order` type"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// A pure-Sky member of a bare kernel qualifier's home (`Task.bestEffort`,
// `Task.unless`, `Task.toResult`, `Maybe.isJust`) type-checks with NO import,
// with the precise type of its `.sky` definition. Before the fix each was
// `[E1001] Undefined name` (`hir::implicit_qualifier_homes`).
// ─────────────────────────────────────────────────────────────────────────────

const NO_IMPORT_HEAD: &str = "module Main exposing (main)\n\
    import Std.Log exposing (println)\n";

#[test]
fn pure_sky_members_of_an_implicit_qualifier_check_with_no_import() {
    let src = format!(
        "{NO_IMPORT_HEAD}\n\
         step : Int -> Task Error (Task.Step Int Int)\n\
         step n =\n    if n >= 3 then\n        Task.succeed (Task.Done n)\n\n    else\n        Task.succeed (Task.Loop (n + 1))\n\n\
         main =\n    Task.run\n        (Task.bestEffort (println \"a\")\n            \
         |> Task.andThen (\\_ -> Task.unless (Maybe.isJust (Just 1)) (println \"b\"))\n            \
         |> Task.andThen (\\_ -> Task.toResult (Task.loop step 0))\n            \
         |> Task.andThen (\\_ -> println \"c\")\n        )\n"
    );
    let codes = error_codes(&src);
    assert!(
        codes.is_empty(),
        "no-import Task helpers must check; got {codes:?}"
    );
}

#[test]
fn pure_sky_member_with_no_import_keeps_its_precise_type() {
    // `Task.unless : Bool -> Task e () -> Task e ()`: a String condition is a
    // type error, so the member resolved to the typed `.sky` definition, not a
    // fresh flexible variable.
    let src =
        format!("{NO_IMPORT_HEAD}\nmain =\n    Task.run (Task.unless \"yes\" (println \"b\"))\n");
    assert!(
        type_errors(&src) > 0,
        "`Task.unless \"yes\"` must be a type error"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Type names under a bare kernel qualifier with NO import. A kernel-backed type
// (no `.sky` declaration) and a type of the home still check; a type the home
// does not have is `[E1001]` (`hir` `Resolver::implicit_home_type`). Before,
// `Time.Parts` checked and named `Std.Time`'s record, and `Time.NoSuchType`
// checked as an unknown nominal type.
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn kernel_backed_and_home_types_check_with_no_import() {
    let src = format!(
        "{NO_IMPORT_HEAD}\n\
         count : Dict.Dict String Int -> Set.Set Int -> Maybe.Maybe Int -> Int\n\
         count d s m =\n    Dict.size d + Set.size s + Maybe.withDefault 0 m\n\n\
         later : Int -> Task.Task Error Int\n\
         later n =\n    Task.succeed n\n\n\
         cmd : Process.Command\n\
         cmd =\n    Process.command \"ls\"\n\n\
         main =\n    Task.run (later (count Dict.empty Set.empty (Just 1)) |> Task.andThen (\\_ -> println \"ok\"))\n"
    );
    let codes = error_codes(&src);
    assert!(
        codes.is_empty(),
        "kernel-backed and home types must check with no import; got {codes:?}"
    );
}

#[test]
fn a_type_the_implicit_home_lacks_is_e1001() {
    for ty in ["Time.Parts", "Time.NoSuchType"] {
        let src = format!(
            "{NO_IMPORT_HEAD}\nf : {ty} -> Int\nf p =\n    0\n\nmain =\n    println (String.fromInt (f 1))\n"
        );
        let codes = error_codes(&src);
        assert!(
            codes.iter().any(|c| c == "E1001"),
            "`{ty}` with no import must be E1001; got {codes:?}"
        );
    }
}

/// The Judge repro gives ONE diagnostic: the `[E1001]` with the import hint.
/// The type checker used to read the rejected `Time.Parts` as `Std.Time`'s
/// record by its bare name and added a second, wrong `[E2001]` (the call's
/// record "is missing field(s): abbreviation, …").
#[test]
fn an_unknown_qualified_type_gives_one_diagnostic() {
    for (import, ty) in [("", "Time.Parts")] {
        let src = format!(
            "{NO_IMPORT_HEAD}{import}\nf : {ty} -> Int\nf p =\n    p.weekday\n\n\
             main =\n    println (String.fromInt (f {{ year = 1 }}))\n"
        );
        let root = repo_root();
        let mut db = SourceDb::new();
        for (n, parse) in &load_stdlib(&root) {
            db.add_module(n, parse.clone());
        }
        let mid = db.add_module("Main", syntax::parse(&src, base::FileId(0)));
        let errs: Vec<(String, String)> = ty::check_modules(&db, &[mid])
            .diagnostics
            .iter()
            .filter(|d| d.severity == diagnostics::Severity::Error)
            .map(|d| (d.code.0.clone(), d.message.clone()))
            .collect();
        assert_eq!(
            errs.len(),
            1,
            "`{ty}`: exactly one error expected: {errs:?}"
        );
        assert_eq!(errs[0].0, "E1001", "`{ty}`: {errs:?}");
        if import.is_empty() {
            assert!(
                errs[0]
                    .1
                    .contains("`Parts` is in `Std.Time`: add `import Std.Time as Time`"),
                "{errs:?}"
            );
        }
    }
}

/// Errors (code, message) of a `Main` checked with the stdlib and `extra`
/// project modules.
fn errors_with(extra: &[(&str, &str)], main_src: &str) -> Vec<(String, String)> {
    let root = repo_root();
    let mut db = SourceDb::new();
    for (n, parse) in &load_stdlib(&root) {
        db.add_module(n, parse.clone());
    }
    let mut ids = Vec::new();
    for (n, src) in extra {
        ids.push(db.add_module(n, syntax::parse(src, base::FileId(0))));
    }
    ids.push(db.add_module("Main", syntax::parse(main_src, base::FileId(0))));
    ty::check_modules(&db, &ids)
        .diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| (d.code.0.clone(), d.message.clone()))
        .collect()
}

/// The Judge repro: `Lib.Db` exports only `Conn`, and `Main` names five
/// kernel-implicit types through its alias. Each is ONE `[E1001]`, with no
/// second error from a type picked by its bare name.
#[test]
fn kernel_implicit_types_under_a_user_alias_are_e1001_with_no_cascade() {
    let lib = "module Lib.Db exposing (Conn)\n\ntype alias Conn =\n    { n : Int }\n";
    let main = format!(
        "{NO_IMPORT_HEAD}import Lib.Db as L\n\n\
         g : L.Error -> L.Db -> L.Session -> L.Cmd Int -> Int\n\
         g e d s c =\n    0\n\n\
         f : L.Request -> Int\nf r =\n    r.method\n\n\
         main =\n    println \"ok\"\n"
    );
    let errs = errors_with(&[("Lib.Db", lib)], &main);
    assert_eq!(errs.len(), 5, "{errs:?}");
    for name in ["Error", "Db", "Session", "Cmd", "Request"] {
        assert!(
            errs.iter().any(|(c, m)| c == "E1001"
                && m.contains(&format!("L.{name}"))
                && m.contains(&format!("does not export a type `{name}`"))),
            "`L.{name}`: {errs:?}"
        );
    }
}

/// A qualified kernel type never names a same-named local type by its bare
/// name: with a local `type alias Value = { n : Int }`, `JsonEnc.Value` is the
/// JSON value, so reading the field `n` from it is a type error.
#[test]
fn a_qualified_kernel_type_is_not_captured_by_a_local_type() {
    let main = format!(
        "{NO_IMPORT_HEAD}\ntype alias Value =\n    {{ n : Int }}\n\n\
         f : JsonEnc.Value -> Int\nf v =\n    v.n\n\n\
         main =\n    println (String.fromInt 1)\n"
    );
    let errs = errors_with(&[], &main);
    assert!(
        errs.iter().any(|(c, _)| c == "E2001"),
        "`JsonEnc.Value` must not be the local record: {errs:?}"
    );
}

/// An unexported stdlib type (`Ui.Html`) is one `[E1001]` (#349, a warning in
/// v0.32.1). It is never a same-named local type, so no second error follows.
#[test]
fn an_unexported_stdlib_type_is_e1001_not_a_local_type() {
    let main = format!(
        "{NO_IMPORT_HEAD}import Std.Ui as Ui\n\ntype alias Html a =\n    {{ n : a }}\n\n\
         f : Ui.Html Int -> Int\nf h =\n    h.n\n\n\
         main =\n    println (String.fromInt 1)\n"
    );
    let errs = errors_with(&[], &main);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].0, "E1001", "{errs:?}");
    assert!(
        errs[0].1.contains("use `Html.Html` from `Std.Html`"),
        "{errs:?}"
    );
}

/// The Judge repros `cap3` / `cap4`: a module's own `type alias Value` does not
/// capture the BARE `Value` of the stdlib signatures (`JsonEnc.int : Int ->
/// Value`). A signature resolves its bare names where it is written.
#[test]
fn a_local_alias_does_not_capture_a_stdlib_signature() {
    let head = "module Main exposing (main)\n\n\
                import Sky.Core.Json.Encode as JsonEnc\n\
                import Std.Log exposing (println)\n\n\
                type alias Value =\n    { n : Int }\n\n";
    let cap3 = format!(
        "{head}e : JsonEnc.Value -> String\ne v =\n    JsonEnc.encode 0 v\n\n\
         main =\n    println (e (JsonEnc.int 1))\n"
    );
    assert_eq!(errors_with(&[], &cap3), vec![], "cap3");
    let cap4 = format!(
        "{head}k : Value -> Int\nk v =\n    v.n\n\n\
         e : JsonEnc.Value -> String\ne v =\n    JsonEnc.encode 0 v\n\n\
         main =\n    println (e (JsonEnc.int (k {{ n = 1 }})))\n"
    );
    assert_eq!(errors_with(&[], &cap4), vec![], "cap4");
}

/// The probe for each stdlib type name: an expression whose type comes only
/// from stdlib signatures, read as the record `{ n : Int }`. It must be an
/// error whether the same-named record alias is in `Main` or in a user
/// module `Main` imports (before the fix the alias captured the signature and
/// `.n` checked clean).
const CAPTURE_PROBES: &[(&str, &str)] = &[
    ("Value", "(JsonEnc.int 1).n"),
    ("Decoder", "JsonDec.int.n"),
    ("Response", "(Server.text \"x\").n"),
    ("Html", "(Html.text \"x\").n"),
    ("Element", "(Ui.text \"x\").n"),
    (
        "Error",
        "(case JsonDec.decodeString JsonDec.int \"1\" of\n            Ok _ ->\n                0\n\n            Err e ->\n                e.n\n        )",
    ),
];

fn probe_main(alias_here: Option<&str>, import_lib: bool, probe: &str) -> String {
    let mut s = String::from(
        "module Main exposing (main)\n\n\
         import Sky.Core.Json.Encode as JsonEnc\n\
         import Sky.Core.Json.Decode as JsonDec\n\
         import Sky.Http.Server as Server\n\
         import Std.Html as Html\n\
         import Std.Ui as Ui\n\
         import Std.Log exposing (println)\n",
    );
    if import_lib {
        s.push_str("import Lib\n");
    }
    if let Some(n) = alias_here {
        s.push_str(&format!("\n\ntype alias {n} =\n    {{ n : Int }}\n"));
    }
    s.push_str(&format!(
        "\n\nprobe : Int\nprobe =\n    {probe}\n\n\nmain =\n    println (String.fromInt probe)\n"
    ));
    s
}

#[test]
fn a_user_alias_named_like_a_stdlib_type_never_captures_a_stdlib_signature() {
    for (name, probe) in CAPTURE_PROBES {
        let here = errors_with(&[], &probe_main(Some(name), false, probe));
        assert!(
            here.iter().any(|(c, _)| c == "E2001"),
            "alias `{name}` in Main captured a stdlib signature: {here:?}"
        );
        let lib = format!(
            "module Lib exposing ({name}, one)\n\n\ntype alias {name} =\n    {{ n : Int }}\n\n\n\
             one : {name}\none =\n    {{ n = 1 }}\n"
        );
        let there = errors_with(&[("Lib", &lib)], &probe_main(None, true, probe));
        assert!(
            there.iter().any(|(c, _)| c == "E2001"),
            "alias `{name}` in an imported module captured a stdlib signature: {there:?}"
        );
    }
}

/// A user alias named like a stdlib type, used with the stdlib functions of
/// that type, checks clean (the cap3 shape for every name).
#[test]
fn stdlib_calls_check_clean_beside_a_same_named_user_alias() {
    for name in [
        "Value", "Decoder", "Request", "Response", "Html", "Element", "Model",
    ] {
        let probe = "String.length (JsonEnc.encode 0 (JsonEnc.int 1))\n        \
                     + (Result.withDefault 0 (JsonDec.decodeString JsonDec.int \"1\"))";
        let errs = errors_with(&[], &probe_main(Some(name), false, probe));
        assert_eq!(errs, vec![], "alias `{name}`");
    }
}

/// D7 at unit level (the `spa-route-module` fixture served 500): `App.Route`
/// names the `type Route page` that `Std.App` declares without exporting,
/// never the module's own `type Route`. A route value is not a page.
#[test]
fn an_unexported_stdlib_type_is_its_qualifiers_own_declaration() {
    let head = "module Main exposing (main)\n\n\
                import Std.App as App\n\
                import Std.Log exposing (println)\n\n\n\
                type Route\n    = Home\n    | Away\n\n\n";
    let ok = format!(
        "{head}routes : List (App.Route Route)\nroutes =\n    [ App.route \"/\" Home ]\n\n\n\
         main =\n    println \"ok\"\n"
    );
    assert_eq!(errors_with(&[], &ok), vec![], "the route table checks");
    // The scheme of `routes` names Std.App's declaration: the lowering reads
    // it to type the route table.
    let root = repo_root();
    let mut db = SourceDb::new();
    for (n, parse) in &load_stdlib(&root) {
        db.add_module(n, parse.clone());
    }
    let m = db.add_module("Main", syntax::parse(&ok, base::FileId(0)));
    let world = ty::World::build(&db);
    let def = db
        .resolve(m)
        .top_defs
        .iter()
        .find(|td| td.name.as_str() == "routes")
        .map(|td| td.def)
        .expect("routes is defined");
    let shown = format!(
        "{:?}",
        world.value_sigs().get(&def).expect("routes has a scheme")
    );
    assert!(
        shown.contains("Std.App.Route"),
        "`App.Route` is Std.App's Route: {shown}"
    );
}

/// `App.Request` (a kernel-implicit name `Std.App` does not export) is the one
/// stdlib alias `Sky.Http.Server.Request`, the record `App.withRequest`
/// passes, as in v0.32.0. v0.32.1 made it an opaque kernel type, so an app's
/// `admit : App.Request -> Model -> ( Model, Cmd Msg )` hook failed with
/// `record vs Request`, and reading a field of it failed too.
#[test]
fn a_kernel_implicit_record_under_a_stdlib_qualifier_is_its_one_alias() {
    let main = format!(
        "{NO_IMPORT_HEAD}import Std.App as App\nimport Sky.Http.Server as Server\n\n\
         path : App.Request -> String\npath r =\n    r.path\n\n\
         same : Server.Request -> String\nsame r =\n    path r\n\n\
         main =\n    println \"ok\"\n"
    );
    let errs = errors_with(&[], &main);
    assert!(errs.is_empty(), "{errs:?}");
}

/// The rule above holds only where the qualifier's module itself names the
/// bare type: the HTTP client `Sky.Core.Http` never names `Request`, so
/// `Http.Request` keeps its v0.32.1 meaning and reading a server field of it
/// stays an error.
#[test]
fn a_kernel_implicit_name_under_a_module_that_never_names_it_is_unchanged() {
    let main = format!(
        "{NO_IMPORT_HEAD}import Sky.Core.Http as Http\n\n\
         path : Http.Request -> String\npath r =\n    r.path\n\n\
         main =\n    println \"ok\"\n"
    );
    let errs = errors_with(&[], &main);
    assert!(
        !errs.is_empty(),
        "`Http.Request` is not the server request record"
    );
}
