//! Differential tests for the table read-back (`Infer::read_back_ref`).
//!
//! The owned read-back (`Infer::read_back`, one `Ty` tree per recorded
//! expression) is the oracle. For every def of a large corpus — the whole
//! stdlib, every `examples/*` project, the accept and reject corpora, and
//! generated large-record programs — inference runs ONCE, and both read-backs
//! drain the same solved union-find. Every recorded expression and local must
//! read back to the same `Ty`, in both memo modes (top-level roots only, and
//! every untainted sub-root).

use super::*;
use hir::SourceDb;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

/// Drain `infer`'s recorded vars both ways and compare. Returns a mismatch
/// description, or `None`.
fn compare_drains(infer: &mut Infer<'_>, what: &str) -> Option<String> {
    let exprs = infer.expr_vars.clone();
    let locals = infer.local_vars.clone();
    // Oracle: one owned read-back per entry, last write wins (the
    // `infer_def_typed` loop).
    let mut want_e: HashMap<ExprId, Ty> = HashMap::new();
    for (e, tv) in &exprs {
        let t = infer.read_back(*tv);
        want_e.insert(*e, t);
    }
    let mut want_l: HashMap<LocalId, Ty> = HashMap::new();
    for (l, tv) in &locals {
        let t = infer.read_back(*tv);
        want_l.insert(*l, t);
    }
    for share in [false, true] {
        let mut target = ReadBackTarget::new();
        let mut sink = ReadBackSink::into_target(&mut target).with_subroot_sharing(share);
        let mut got_e: HashMap<ExprId, TyRef> = HashMap::new();
        for (e, tv) in &exprs {
            let r = infer.read_back_ref(*tv, &mut sink);
            got_e.insert(*e, r);
        }
        let mut got_l: HashMap<LocalId, TyRef> = HashMap::new();
        for (l, tv) in &locals {
            let r = infer.read_back_ref(*tv, &mut sink);
            got_l.insert(*l, r);
        }
        if got_e.len() != want_e.len() || got_l.len() != want_l.len() {
            return Some(format!("{what}: key sets differ (share={share})"));
        }
        for (e, t) in &want_e {
            let got = sink.get(got_e[e]);
            if &got != t {
                return Some(format!(
                    "{what}: expr {e:?} (share={share})\n  owned: {}\n  table: {}",
                    t.render(),
                    got.render()
                ));
            }
        }
        for (l, t) in &want_l {
            let got = sink.get(got_l[l]);
            if &got != t {
                return Some(format!(
                    "{what}: local {l:?} (share={share})\n  owned: {}\n  table: {}",
                    t.render(),
                    got.render()
                ));
            }
        }
    }
    None
}

/// The checker's drain (`recorded_expr_table`) against the owned one
/// (`recorded_expr_types`): the same entries in the same push order, with
/// duplicates; the same `[E2008]` key list per entry from the memoised scan;
/// the same last-wins lookup per expression.
fn compare_checker_table(infer: &mut Infer<'_>, what: &str) -> Option<String> {
    let saved = infer.expr_vars.clone();
    let owned = infer.recorded_expr_types();
    infer.expr_vars = saved.clone();
    let (refs, table) = infer.recorded_expr_table();
    infer.expr_vars = saved;
    if owned.len() != refs.len() {
        return Some(format!(
            "{what}: checker table length {} vs {}",
            refs.len(),
            owned.len()
        ));
    }
    let mut memo = HashMap::new();
    for ((e1, t), (e2, r)) in owned.iter().zip(refs.iter()) {
        if e1 != e2 {
            return Some(format!(
                "{what}: checker table order differs at {e1:?} / {e2:?}"
            ));
        }
        let got = table.get(*r);
        if &got != t {
            return Some(format!(
                "{what}: checker expr {e1:?}\n  owned: {}\n  table: {}",
                t.render(),
                got.render()
            ));
        }
        let want_keys = crate::dictkey::unsupported_keys(t);
        let got_keys = crate::dictkey::unsupported_keys_ref(&table, *r, &mut memo);
        if want_keys != *got_keys {
            return Some(format!("{what}: Dict-key list differs at {e1:?}"));
        }
    }
    let want: HashMap<ExprId, Ty> = owned.into_iter().collect();
    let view = crate::tytable::ExprTypes::new(&refs, &table);
    for (e, t) in &want {
        if view.get(e).as_ref() != Some(t) {
            return Some(format!("{what}: last-wins lookup differs at {e:?}"));
        }
    }
    None
}

/// Which inference entry a def is driven through.
#[derive(Clone, Copy)]
enum Mode {
    /// `compute_body_types` (the lowerer's table).
    Lower,
    /// `body_types_annotated` (hover / completion).
    Tooling,
    /// `check_modules` (record_exprs + the annotation gate).
    Check,
}

/// Infer `body` in `mode`, with or without the record fast paths. Returns the
/// run's `Infer` for draining and a summary of everything a caller can
/// observe: the errors (code, message, span), the variables allocated, the
/// recorded types in push order, the obligations and inferred bounds.
fn drive<'a>(
    world: &'a World,
    db: &'a SourceDb,
    def: DefId,
    body: &Body,
    mode: Mode,
    no_fast: bool,
) -> (Infer<'a>, String) {
    drive_with(world, db, def, body, mode, no_fast, false, false)
}

/// [`drive`], also with the frozen ground sub-trees off (`no_ground`, #350),
/// or with every declared scheme instantiated from an owned rebuild
/// (`owned`, #350 P2c: the reference the store walk must equal).
#[allow(clippy::too_many_arguments)]
fn drive_with<'a>(
    world: &'a World,
    db: &'a SourceDb,
    def: DefId,
    body: &Body,
    mode: Mode,
    no_fast: bool,
    no_ground: bool,
    owned: bool,
) -> (Infer<'a>, String) {
    // The summary below reads back every expression's type with the owned
    // read-back, in this one run: on a 240-field codec chain in stale mode
    // that is millions of frames, far more than a check does. The runs are
    // compared with each other, not against the step budget.
    super::NO_STEP_BUDGET.with(|f| f.set(true));
    let mut inf = Infer::new(world, db).with_self_def(Some(def));
    inf.no_fast_paths = no_fast;
    inf.no_ground_subtrees = no_ground;
    inf.owned_schemes = owned;
    let result = match mode {
        Mode::Lower => {
            inf = inf.with_inferred(true);
            inf.infer_def_vars(body).map(|(v, ps)| {
                let mut s = inf.read_back(v).render();
                for p in ps {
                    s.push_str(&format!(" | {}", inf.read_back(p).render()));
                }
                s
            })
        }
        Mode::Tooling => {
            inf = inf
                .with_inferred(true)
                .with_expected_sig(world.value_sigs().get(&def));
            inf.infer_def_vars(body)
                .map(|(v, _)| inf.read_back(v).render())
        }
        Mode::Check => {
            inf = inf.with_record_exprs(true);
            // The store view (#350 C5); with `owned`, its owned rebuild.
            match world.value_sigs().get(&def) {
                Some(s) => {
                    inf.infer_def_against_sig(body, s);
                    None
                }
                None => inf.infer_def(body).map(|t| t.render()),
            }
        }
    };
    let mut out = format!("result={result:?} vars={}\n", inf.uf.var_count());
    for e in &inf.errors {
        out.push_str(&format!("error {} {:?} {}\n", e.code, e.span, e.message));
    }
    for (e, tv) in inf.expr_vars.clone() {
        out.push_str(&format!("expr {e:?} {}\n", inf.read_back(tv).render()));
    }
    for (l, tv) in inf.local_vars.clone() {
        out.push_str(&format!("local {l:?} {}\n", inf.read_back(tv).render()));
    }
    out.push_str(&format!(
        "obligations={} bounds={:?} vr={:?}\n",
        inf.obligations.len(),
        inf.inferred_bounds,
        inf.last_vr.as_ref().map(|(t, v, _)| (t.render(), v.len()))
    ));
    (inf, out)
}

/// Check every def of `check` (module ids in `db`) in the lowering mode
/// (`compute_body_types`), the tooling mode (`body_types_annotated`) and the
/// checker mode (`check_modules`): the record fast paths change nothing a
/// caller can observe, and the table read-back equals the owned one. Returns
/// (defs checked, mismatches).
fn check_program(db: &SourceDb, check: &[base::ModuleId], label: &str) -> (usize, Vec<String>) {
    let world = World::build(db);
    // Every run below shares one ground descriptor cache, as a check does
    // (#350 C2): the descriptors one def's run built serve the next def's.
    // The references (`no_ground`, node by node, `FORCE_EAGER_GROUND`) are
    // unchanged by it.
    let _shapes = crate::ground_shape_scope(&world);
    let mut n = 0usize;
    let mut bad = Vec::new();
    for &m in check {
        let resolved = db.resolve(m);
        let mut defs: Vec<_> = resolved.bodies.iter().collect();
        defs.sort_by_key(|(d, _)| **d);
        for (def, body) in defs {
            n += 1;
            for (mode, tag) in [
                (Mode::Lower, "lower"),
                (Mode::Tooling, "tooling"),
                (Mode::Check, "check"),
            ] {
                let what = format!("{label} {}::{def:?} [{tag}]", db.module_name(m));
                let (mut fast, fast_sum) = drive(&world, db, *def, body, mode, false);
                let (_, slow_sum) = drive(&world, db, *def, body, mode, true);
                // Only the frozen ground sub-trees off (#350): the same
                // variable count, read-back, errors and obligations.
                let (_, eager_sum) = drive_with(&world, db, *def, body, mode, false, true, false);
                // Every declared scheme instantiated from an owned rebuild
                // (#350 P2c): the store walk is the same run.
                let (_, owned_sum) = drive_with(&world, db, *def, body, mode, false, false, true);
                // Ground instances stored node by node and equal ground
                // sub-trees unified node by node (#350 1d / 1c off): every
                // resolved type, error and obligation is the same.
                crate::unify::FORCE_EAGER_GROUND.with(|f| f.set(true));
                let (_, nodewise_sum) = drive(&world, db, *def, body, mode, false);
                crate::unify::FORCE_EAGER_GROUND.with(|f| f.set(false));
                // Frozen ranges and links kept, but every frozen node read
                // through its children, as a thawed node reads (#350 C3b):
                // the clean mode's whole-descriptor reads, the field reads
                // from a descriptor and the partial record rows change no
                // type, error, obligation or variable count.
                crate::unify::FORCE_GROUND_STALE.with(|f| f.set(true));
                let (_, stale_sum) = drive(&world, db, *def, body, mode, false);
                crate::unify::FORCE_GROUND_STALE.with(|f| f.set(false));
                if fast_sum != stale_sum {
                    let line = fast_sum
                        .lines()
                        .zip(stale_sum.lines())
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("clean: {a}\n  stale: {b}"))
                        .unwrap_or_else(|| "line counts differ".to_string());
                    bad.push(format!("{what}: clean frozen reads differ\n  {line}"));
                }
                if fast_sum != nodewise_sum {
                    let line = fast_sum
                        .lines()
                        .zip(nodewise_sum.lines())
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("ranges: {a}\n  nodewise: {b}"))
                        .unwrap_or_else(|| "line counts differ".to_string());
                    bad.push(format!("{what}: frozen ranges differ\n  {line}"));
                }
                if fast_sum != owned_sum {
                    let line = fast_sum
                        .lines()
                        .zip(owned_sum.lines())
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("store: {a}\n  owned: {b}"))
                        .unwrap_or_else(|| "line counts differ".to_string());
                    bad.push(format!("{what}: store instantiation differs\n  {line}"));
                }
                if fast_sum != eager_sum {
                    let line = fast_sum
                        .lines()
                        .zip(eager_sum.lines())
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("frozen: {a}\n  eager: {b}"))
                        .unwrap_or_else(|| "line counts differ".to_string());
                    bad.push(format!("{what}: frozen ground sub-trees differ\n  {line}"));
                }
                if fast_sum != slow_sum {
                    let line = fast_sum
                        .lines()
                        .zip(slow_sum.lines())
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("fast: {a}\n  slow: {b}"))
                        .unwrap_or_else(|| "line counts differ".to_string());
                    bad.push(format!("{what}: fast path differs\n  {line}"));
                }
                if matches!(mode, Mode::Check) {
                    bad.extend(compare_checker_table(&mut fast, &what));
                }
                bad.extend(compare_drains(&mut fast, &what));
            }
        }
    }
    (n, bad)
}

/// The stdlib parsed once for every test of this module: each program below
/// is the stdlib plus its own modules, and there are hundreds of them. A
/// parse is immutable and its clone shares the tree.
fn stdlib_parses() -> &'static [(String, syntax::Parse)] {
    static STDLIB: std::sync::OnceLock<Vec<(String, syntax::Parse)>> = std::sync::OnceLock::new();
    STDLIB.get_or_init(|| crate::reject_corpus::load_stdlib(&repo_root()))
}

fn stdlib_db() -> (SourceDb, Vec<base::ModuleId>) {
    let mut db = SourceDb::new();
    let mut ids = Vec::new();
    for (n, parse) in stdlib_parses() {
        ids.push(db.add_module(n, parse.clone()));
    }
    (db, ids)
}

/// A program made of the stdlib plus `modules`; returns the ids of `modules`.
fn program(modules: Vec<(String, syntax::Parse)>) -> (SourceDb, Vec<base::ModuleId>) {
    let (mut db, _) = stdlib_db();
    let ids = modules
        .into_iter()
        .map(|(n, p)| db.add_module(&n, p))
        .collect();
    (db, ids)
}

fn parse_named(src: &str) -> (String, syntax::Parse) {
    let parse = syntax::parse(src, base::FileId(0));
    let name = parse
        .tree()
        .module_header()
        .and_then(|h| h.name())
        .map(|n| n.text())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Main".to_string());
    (name, parse)
}

/// The generated large-record programs (the shapes that motivated the table).
fn generated() -> Vec<(String, String)> {
    let n = 120;
    let fields: Vec<String> = (0..n).map(|i| format!("f{i} : String")).collect();
    let steps: Vec<String> = (0..n)
        .map(|i| format!("        |> Codec.field \"f{i}\" .f{i} Codec.string"))
        .collect();
    let codec = format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Std.Codec as Codec exposing (Codec)\nimport Std.Log exposing (println)\n\n\
         type alias Big =\n    {{ {}\n    }}\n\n\
         bigCodec : Codec Big\nbigCodec =\n    Codec.object Big\n{}\n        |> Codec.buildObject\n\n\
         main =\n    println \"x\"\n",
        fields.join("\n    , "),
        steps.join("\n")
    );
    let mut mf = Vec::new();
    let mut arms = Vec::new();
    let mut reads = Vec::new();
    for k in 0..60 {
        mf.push(format!("f{k} : String"));
        mf.push(format!("n{k} : List Int"));
        arms.push(format!(
            "        Set{k} s ->\n            ( {{ model | f{k} = s ++ model.f{k}, n{k} = List.length model.n{k} :: model.n{k} }}, model.f{k} )\n"
        ));
        reads.push(format!("model.f{k}"));
    }
    let ctors: Vec<String> = (0..60).map(|k| format!("Set{k} String")).collect();
    let model = format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.List as List\nimport Sky.Core.String as String\n\
         import Std.Log exposing (println)\n\n\
         type alias Model =\n    {{ {}\n    }}\n\n\
         type Msg\n    = {}\n\n\
         update msg model =\n    case msg of\n{}\n\n\
         view model =\n    String.concat [ {} ]\n\n\
         helper m =\n    {{ m | f0 = \"a\" }}\n\n\
         main =\n    println \"x\"\n",
        mf.join("\n    , "),
        ctors.join("\n    | "),
        arms.join("\n"),
        reads.join(", ")
    );
    // Record accesses and updates that clash, miss a field, nest, or meet a
    // non-record: the fast path's error behaviour must equal the general one.
    let errors = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n\
         type alias Inner =\n    { a : Int, b : String }\n\n\
         type alias Outer =\n    { inner : Inner, name : String, tags : List String }\n\n\
         o0 : Outer\no0 =\n    { inner = { a = 1, b = \"x\" }, name = \"n\", tags = [] }\n\n\
         clash1 : Outer -> Outer\nclash1 o =\n    { o | name = 3 }\n\n\
         clash2 o =\n    { o | name = 3, tags = \"t\" }\n\n\
         missing o =\n    { o | nope = 1 }\n\n\
         nested : Outer -> Outer\nnested o =\n    { o | inner = { a = o.inner.a + 1, b = o.inner.b } }\n\n\
         nestedBad : Outer -> Int\nnestedBad o =\n    o.inner.c\n\n\
         notRecord =\n    (5).field\n\n\
         poly r =\n    { r | name = r.name ++ \"!\" }\n\n\
         usePoly =\n    ( poly o0, poly { name = \"q\" }, (poly o0).inner.a )\n\n\
         sameTwice o =\n    ( o.name, o.name, { o | name = o.name, tags = o.tags } )\n\n\
         main =\n    clash1 o0\n";
    // Offending `Dict` keys in several places of one type and in several
    // expressions, nested in records, functions and other dicts' values.
    let dict_keys = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Dict as Dict exposing (Dict)\n\n\
         type alias M =\n    { grid : Dict ( Int, Int ) String, nest : Dict String (Dict ( Int, Int ) Int), ok : Dict String Int }\n\n\
         m0 =\n    { grid = Dict.insert ( 1, 2 ) \"a\" Dict.empty, nest = Dict.empty, ok = Dict.empty }\n\n\
         f m =\n    ( m.grid, Dict.insert ( 3, 4 ) \"b\" m.grid, \\k -> Dict.get k m.grid, m.nest )\n\n\
         g =\n    Dict.insert { a = 1 } 2 Dict.empty\n\n\
         main =\n    f m0\n";
    // The D2 / #166 closes: an annotated record param updated in many arms
    // (the close after the first finds the base already the declared record),
    // a nested record and a polymorphic field, a callsite-harvested param, an
    // annotated and an unannotated record def as an update base, and a clash
    // that leaves `Error` in the base before a later update.
    let mut amf = vec![
        "inner : { a : Int, b : List String }".to_string(),
        "pick : Maybe ( Int, String )".to_string(),
        "fn : Int -> String".to_string(),
    ];
    let mut aarms = Vec::new();
    for k in 0..12 {
        amf.push(format!("f{k} : String"));
        aarms.push(format!(
            "        Set{k} s ->\n            ( {{ model | f{k} = s ++ model.f{k} }}, model.f{k} )\n"
        ));
    }
    aarms.push(
        "        Inner n ->\n            ( { model | inner = { a = n, b = [] } }, \"i\" )\n"
            .to_string(),
    );
    aarms.push("        Bad ->\n            ( { model | f0 = 1 }, \"b\" )\n".to_string());
    let actors: Vec<String> = (0..12).map(|k| format!("Set{k} String")).collect();
    let afields: Vec<String> = (0..12).map(|k| format!("f{k} = \"\"")).collect();
    let closes = format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.String as String\nimport Std.Log exposing (println)\n\n\
         type alias Model =\n    {{ {}\n    }}\n\n\
         type alias Box a =\n    {{ item : a, label : String }}\n\n\
         type Msg\n    = {}\n    | Inner Int\n    | Bad\n\n\
         update : Msg -> Model -> ( Model, String )\n\
         update msg model =\n    case msg of\n{}\n\
         m0 : Model\nm0 =\n    {{ inner = {{ a = 0, b = [] }}, pick = Nothing, fn = String.fromInt, {} }}\n\n\
         plain =\n    {{ x = 1, y = \"y\" }}\n\n\
         fromAnnotated =\n    ( {{ m0 | f0 = \"a\" }}, {{ m0 | f1 = \"b\" }}, {{ m0 | f2 = \"c\" }} )\n\n\
         fromPlain =\n    ( {{ plain | x = 2 }}, {{ plain | y = \"z\" }} )\n\n\
         step model =\n    ( {{ model | f0 = \"x\" }}, {{ model | f1 = \"y\" }}, {{ model | f2 = model.f3 }} )\n\n\
         useStep =\n    step m0\n\n\
         boxed : Box Int -> Box Int\nboxed b =\n    {{ {{ b | item = 1 }} | label = \"l\" }}\n\n\
         main =\n    println \"x\"\n",
        amf.join("\n    , "),
        actors.join("\n    | "),
        aarms.join("\n"),
        afields.join(", ")
    );
    // The annotation gate read from the store (#350 C5, F14): a fully ground
    // annotation (whole model, every part frozen), the same with a body that
    // contradicts it, an `any` inside an alias two parameters share (a fresh
    // variable per occurrence), an `any` result filled by the body, a
    // top-level value with and without `any` (the value restriction reads
    // the annotation), the arity gate, a `number` annotation and a scheme
    // whose quantifier sits inside a shared sub-tree.
    let gate = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.List as List\nimport Sky.Core.Dict as Dict exposing (Dict)\n\
         import Std.Log exposing (println)\n\n\
         type alias Model =\n    { a : Int, b : String, c : List ( Int, String ), d : { e : Bool } }\n\n\
         type alias Wild =\n    { v : any, w : List any }\n\n\
         type alias Pair x =\n    { l : x, r : List x }\n\n\
         ground : Model -> Model -> ( Model, Int )\nground m n =\n    ( { m | a = n.a + 1 }, m.a )\n\n\
         groundBad : Model -> Model\ngroundBad m =\n    { m | b = 3 }\n\n\
         groundWhole : Model -> Int\ngroundWhole m =\n    m\n\n\
         wild : Wild -> Wild -> Int\nwild p q =\n    List.length p.w + List.length q.w\n\n\
         wildFill : Int -> any\nwildFill n =\n    [ n ]\n\n\
         cafAny : List any\ncafAny =\n    List.reverse []\n\n\
         cafPlain : List Int\ncafPlain =\n    List.reverse []\n\n\
         cafDict : Dict ( Int, Int ) String\ncafDict =\n    Dict.empty\n\n\
         arity : Int -> Int\narity x y =\n    x\n\n\
         num : number -> number\nnum x =\n    x * 2\n\n\
         shared : Pair a -> Pair a -> a\nshared p q =\n    p.l\n\n\
         sharedBad : Pair a -> Pair b -> a\nsharedBad p q =\n    q.l\n\n\
         main =\n    println \"x\"\n";
    vec![
        ("annotation_gate".into(), gate.to_string()),
        ("codec_chain".into(), codec),
        ("model_app".into(), model),
        ("record_closes".into(), closes),
        ("record_errors".into(), errors.to_string()),
        ("dict_keys".into(), dict_keys.to_string()),
    ]
}

fn on_big_stack<F: FnOnce() + Send + 'static>(f: F) {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("test body panicked");
}

#[test]
fn table_readback_matches_owned_readback_stdlib() {
    on_big_stack(|| {
        let (db, ids) = stdlib_db();
        let (n, bad) = check_program(&db, &ids, "stdlib");
        assert!(n > 1000, "stdlib defs checked: {n}");
        assert!(
            bad.is_empty(),
            "{} mismatches:\n{}",
            bad.len(),
            bad.join("\n")
        );
    });
}

#[test]
fn table_readback_matches_owned_readback_examples() {
    on_big_stack(|| {
        let root = repo_root();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("src").is_dir())
            // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
            // from CI in general, so it is skipped here by name (this crate cannot read
            // xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks this site).
            .filter(|p| !p.ends_with("76-ai-shell-command"))
            .collect();
        dirs.sort();
        assert!(dirs.len() >= 50, "examples found: {}", dirs.len());
        let mut total = 0;
        let mut bad = Vec::new();
        for d in &dirs {
            let mods = crate::reject_corpus::load_dir(&d.join("src"), "src");
            let (db, ids) = program(mods);
            let label = d.file_name().unwrap().to_string_lossy().to_string();
            let (n, b) = check_program(&db, &ids, &label);
            total += n;
            bad.extend(b);
        }
        assert!(total > 500, "example defs checked: {total}");
        assert!(
            bad.is_empty(),
            "{} mismatches:\n{}",
            bad.len(),
            bad.join("\n")
        );
    });
}

#[test]
fn table_readback_matches_owned_readback_corpora_and_generated() {
    on_big_stack(|| {
        let root = repo_root();
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        crate::reject_corpus::collect_sky(&crate_dir.join("tests/reject/corpus"), &mut files);
        crate::reject_corpus::collect_sky(&crate_dir.join("tests/accept"), &mut files);
        assert!(files.len() >= 80, "corpus files: {}", files.len());
        let _ = root;
        let mut total = 0;
        let mut bad = Vec::new();
        for f in &files {
            let src = std::fs::read_to_string(f).unwrap();
            let (db, ids) = program(vec![parse_named(&src)]);
            let label = f.file_name().unwrap().to_string_lossy().to_string();
            let (n, b) = check_program(&db, &ids, &label);
            total += n;
            bad.extend(b);
        }
        for (label, src) in generated() {
            let (db, ids) = program(vec![parse_named(&src)]);
            let (n, b) = check_program(&db, &ids, &label);
            total += n;
            bad.extend(b);
        }
        assert!(total > 100, "defs checked: {total}");
        assert!(
            bad.is_empty(),
            "{} mismatches:\n{}",
            bad.len(),
            bad.join("\n")
        );
    });
}

/// The checker reads every declared scheme from the world's store (#350 C5:
/// the annotation gate peels and instantiates in the store, the `[E2008]`
/// scan reads it per node). With every scheme rebuilt as an owned tree
/// (`FORCE_OWNED_SCHEMES`, the reference), each program of the reject and
/// accept corpora, the generated programs and the examples gets the same
/// diagnostics, text and order. F14 of the round 2 grill.
///
/// The programs are independent, so they are checked on one worker thread
/// per core: run one after another, this test alone took 520-763 s on a CI
/// runner and was the tail of rust-ci's `test-ty` job, the slowest Linux job
/// of the run (rust-ci runs 52124894297 and 52127264067). The flag is
/// thread-local and each check builds its own world, so a worker sees only
/// its own runs. Every program is still checked both ways, and the
/// mismatches are reported in program order.
#[test]
fn checker_diagnostics_match_owned_schemes() {
    enum Source {
        File(PathBuf),
        Generated(String),
        Example(PathBuf),
    }
    let root = repo_root();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    crate::reject_corpus::collect_sky(&crate_dir.join("tests/reject/corpus"), &mut files);
    crate::reject_corpus::collect_sky(&crate_dir.join("tests/accept"), &mut files);
    let mut programs: Vec<(String, Source)> = Vec::new();
    for f in files {
        programs.push((
            f.file_name().unwrap().to_string_lossy().to_string(),
            Source::File(f),
        ));
    }
    for (label, src) in generated() {
        programs.push((label, Source::Generated(src)));
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("src").is_dir())
        // USER RULE (anzellai/sky#299): excluded from CI in general.
        .filter(|p| !p.ends_with("76-ai-shell-command"))
        .collect();
    dirs.sort();
    for d in dirs {
        programs.push((
            d.file_name().unwrap().to_string_lossy().to_string(),
            Source::Example(d.join("src")),
        ));
    }
    // One slot per program: the diagnostic codes its view run reported, and
    // its mismatch, if any.
    type Outcome = (Vec<String>, Option<String>);
    let slots: Vec<std::sync::Mutex<Option<Outcome>>> = programs
        .iter()
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, programs.len().max(1));
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(512 * 1024 * 1024)
                    .spawn_scoped(scope, || loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((label, source)) = programs.get(i) else {
                            break;
                        };
                        let mods = match source {
                            Source::File(f) => {
                                vec![parse_named(&std::fs::read_to_string(f).unwrap())]
                            }
                            Source::Generated(src) => vec![parse_named(src)],
                            Source::Example(src) => crate::reject_corpus::load_dir(src, "src"),
                        };
                        // One program db for both runs: resolution does not
                        // read the flag, and each check builds its own world.
                        let (db, ids) = program(mods);
                        let run = |owned: bool| {
                            crate::infer::FORCE_OWNED_SCHEMES.with(|f| f.set(owned));
                            let out = crate::check_modules(&db, &ids);
                            crate::infer::FORCE_OWNED_SCHEMES.with(|f| f.set(false));
                            out.diagnostics
                                .iter()
                                .map(|d| format!("{d:?}"))
                                .collect::<Vec<_>>()
                        };
                        let view = run(false);
                        let owned = run(true);
                        let codes = view
                            .iter()
                            .filter_map(|d| {
                                d.find("code: Code(\"")
                                    .map(|i| d[i + 12..i + 17].to_string())
                            })
                            .collect();
                        let bad = (view != owned).then(|| {
                            let line = view
                                .iter()
                                .zip(owned.iter())
                                .find(|(a, b)| a != b)
                                .map(|(a, b)| format!("view: {a}\n  owned: {b}"))
                                .unwrap_or_else(|| {
                                    format!("{} vs {} diagnostics", view.len(), owned.len())
                                });
                            format!("{label}: {line}")
                        });
                        *slots[i].lock().unwrap() = Some((codes, bad));
                    })
                    .expect("spawn")
            })
            .collect();
        for h in handles {
            h.join().expect("a checker worker panicked");
        }
    });
    let mut bad = Vec::new();
    let mut codes: std::collections::BTreeSet<String> = Default::default();
    for (slot, (label, _)) in slots.into_iter().zip(&programs) {
        let (c, b) = slot
            .into_inner()
            .unwrap()
            .unwrap_or_else(|| panic!("{label}: no worker checked this program"));
        codes.extend(c);
        bad.extend(b);
    }
    // Not vacuous: the corpora reach the annotation gate, the arity gate
    // and the `Dict` key scan.
    for c in ["E2001", "E2008"] {
        assert!(codes.contains(c), "no {c} diagnostic: {codes:?}");
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// The precedence a caller reads a def's scheme by (F15 of the round 2
/// grill): bounded, `any`-filled, declared, checker-inferred, app-inferred.
/// `World::caller_scheme_view` (and `numeric::numeric_scheme`, which reads it)
/// gives, for every def of the corpora and the generated programs, the first
/// channel of that list that holds the def.
#[test]
fn caller_scheme_view_keeps_the_lookup_precedence() {
    on_big_stack(|| {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        crate::reject_corpus::collect_sky(&crate_dir.join("tests/reject/corpus"), &mut files);
        let mut srcs: Vec<String> = files
            .iter()
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect();
        srcs.extend(generated().into_iter().map(|(_, s)| s));
        let mut seen = [0usize; 5];
        for src in srcs {
            let (db, ids) = program(vec![parse_named(&src)]);
            let world = crate::TyDb::check_world(&db);
            for m in ids {
                for td in &db.resolve(m).top_defs {
                    let def = &td.def;
                    let chain = [
                        world.bound_check_sigs().get_scheme(def),
                        world.any_result_check_sigs().get_scheme(def),
                        world.value_sigs().get_scheme(def),
                        world.check_sigs().get_scheme(def),
                        world.app_check_sigs().get_scheme(def),
                    ];
                    let first = chain.iter().position(Option::is_some);
                    if let Some(i) = first {
                        seen[i] += 1;
                    }
                    let want = first.and_then(|i| chain[i].clone());
                    let got = world.caller_scheme_view(def).map(|s| s.to_scheme());
                    assert_eq!(got, want, "caller scheme of {def:?}");
                    let num = crate::numeric::numeric_scheme(&world, *def).map(|s| s.to_scheme());
                    assert_eq!(num, want, "numeric scheme of {def:?}");
                }
            }
        }
        // Not vacuous: declared and inferred schemes both answer.
        assert!(seen[2] > 0 && seen[4] > 0, "channels hit: {seen:?}");
    });
}

/// B1: a cyclic union-find graph. `N = Fun(A, P)`, `A = List N`,
/// `P = Maybe N`. Read from `N`, the cycle guard cuts `A` and `P` short
/// (`List Error`, `Maybe Error`); read from `P` alone, `P` is the outer frame
/// and reads deeper. A memo that kept `P`'s value from inside `N`'s read would
/// serve the short form for the second read. The taint rule must refuse it.
#[test]
fn cyclic_subroot_is_not_shared() {
    let mut db = SourceDb::new();
    db.add_module(
        "Main",
        syntax::parse("module Main exposing (x)\n\nx = 1\n", base::FileId(0)),
    );
    let world = World::build(&db);
    let mut inf = Infer::new(&world, &db);
    let n = inf.uf.fresh_flex();
    let a = inf
        .uf
        .fresh(Content::Structure(FlatTy::App(Name::new("List"), vec![n])));
    let p = inf
        .uf
        .fresh(Content::Structure(FlatTy::App(Name::new("Maybe"), vec![n])));
    inf.uf
        .set_content_for_test(n, Content::Structure(FlatTy::Fun(a, p)));
    for share in [false, true] {
        for order in [[n, p, a], [p, n, a], [a, p, n]] {
            let mut target = ReadBackTarget::new();
            let mut sink = ReadBackSink::into_target(&mut target).with_subroot_sharing(share);
            for v in order {
                let r = inf.read_back_ref(v, &mut sink);
                let want = inf.read_back(v);
                assert_eq!(
                    sink.get(r),
                    want,
                    "share={share} order={order:?} root={v:?}: {} vs {}",
                    sink.get(r).render(),
                    want.render()
                );
            }
        }
    }
    // The two reads of `P` really differ, so the test can tell.
    let mut target = ReadBackTarget::new();
    let mut sink = ReadBackSink::into_target(&mut target).with_subroot_sharing(true);
    let from_n = inf.read_back_ref(n, &mut sink);
    let Ok((_, p_inside_n)) = sink.get(from_n).into_fun() else {
        panic!("N reads back as a function");
    };
    assert_ne!(p_inside_n, inf.read_back(p));
}

/// A shared sub-root is read once: reading N arrows over one big record costs
/// the record once, not N times.
#[test]
fn shared_subroot_is_read_once() {
    // The owned read-back below writes out 200 arrows over a 200-field record
    // (about four million nodes) in ONE run, far more than a definition's
    // check: the comparison it makes is not about the step budget.
    super::NO_STEP_BUDGET.with(|f| f.set(true));
    let mut db = SourceDb::new();
    db.add_module(
        "Main",
        syntax::parse("module Main exposing (x)\n\nx = 1\n", base::FileId(0)),
    );
    let world = World::build(&db);
    let mut inf = Infer::new(&world, &db);
    let mut fields = std::collections::BTreeMap::new();
    for i in 0..200 {
        let s = inf
            .uf
            .fresh(Content::Structure(FlatTy::App(Name::new("String"), vec![])));
        fields.insert(Name::new(&format!("f{i}")), s);
    }
    let rec = inf
        .uf
        .fresh(Content::Structure(FlatTy::Record(fields, None)));
    let mut arrows = Vec::new();
    let mut cur = rec;
    for _ in 0..200 {
        cur = inf.uf.fresh(Content::Structure(FlatTy::Fun(rec, cur)));
        arrows.push(cur);
    }
    let mut target = ReadBackTarget::new();
    let mut sink = ReadBackSink::into_target(&mut target).with_subroot_sharing(true);
    for &v in &arrows {
        inf.read_back_ref(v, &mut sink);
    }
    let steps = sink.frames;
    // 200 String leaves + 1 record + 200 arrows, each read once, plus one
    // memo-hit frame per child edge (2 per arrow).
    assert!(steps <= 200 + 1 + 200 + 2 * 200, "read-back steps: {steps}");
    for &v in &arrows {
        let r = inf.read_back_ref(v, &mut sink);
        assert_eq!(sink.get(r), inf.read_back(v));
    }
}

/// The fast record paths change no world channel: the stdlib world and every
/// example's world (value_sigs, inferred_sigs, the check-only channels, the
/// record-result and call-site record channels: `World`'s `==`) are equal
/// built with the fast paths on and off.
#[test]
fn world_is_the_same_with_and_without_fast_paths() {
    on_big_stack(|| {
        let root = repo_root();
        let mut programs: Vec<(String, SourceDb)> = vec![("stdlib".into(), stdlib_db().0)];
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("src").is_dir())
            // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
            // from CI in general, so it is skipped here by name (this crate cannot read
            // xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks this site).
            .filter(|p| !p.ends_with("76-ai-shell-command"))
            .collect();
        dirs.sort();
        for d in &dirs {
            let (db, _) = program(crate::reject_corpus::load_dir(&d.join("src"), "src"));
            programs.push((d.file_name().unwrap().to_string_lossy().to_string(), db));
        }
        for (label, src) in generated() {
            programs.push((label, program(vec![parse_named(&src)]).0));
        }
        let mut bad = Vec::new();
        for (label, db) in &programs {
            let fast = World::build(db);
            FORCE_GENERAL_PATHS.with(|f| f.set(true));
            let slow = World::build(db);
            FORCE_GENERAL_PATHS.with(|f| f.set(false));
            if fast != slow {
                bad.push(label.clone());
            }
            FORCE_NO_GROUND_SUBTREES.with(|f| f.set(true));
            let eager = World::build(db);
            FORCE_NO_GROUND_SUBTREES.with(|f| f.set(false));
            if fast != eager {
                bad.push(format!("{label} (frozen ground sub-trees)"));
            }
            FORCE_OWNED_SCHEMES.with(|f| f.set(true));
            let owned = World::build(db);
            FORCE_OWNED_SCHEMES.with(|f| f.set(false));
            if fast != owned {
                bad.push(format!("{label} (schemes instantiated from the store)"));
            }
            crate::sig::FORCE_OWNED_EXPANSION.with(|f| f.set(true));
            let owned_expansion = World::build(db);
            crate::sig::FORCE_OWNED_EXPANSION.with(|f| f.set(false));
            if fast != owned_expansion {
                bad.push(format!("{label} (aliases expanded into the store)"));
            }
            crate::unify::FORCE_EAGER_GROUND.with(|f| f.set(true));
            let nodewise = World::build(db);
            crate::unify::FORCE_EAGER_GROUND.with(|f| f.set(false));
            if fast != nodewise {
                bad.push(format!("{label} (frozen ranges and ground links)"));
            }
            crate::unify::FORCE_GROUND_STALE.with(|f| f.set(true));
            let stale = World::build(db);
            crate::unify::FORCE_GROUND_STALE.with(|f| f.set(false));
            if fast != stale {
                bad.push(format!("{label} (frozen nodes read whole, #350 C3b)"));
            }
            // The test is not vacuous: the world has signatures.
            assert!(!fast.value_sigs().is_empty(), "{label}: empty world");
        }
        assert!(programs.len() > 50);
        assert!(bad.is_empty(), "worlds differ: {bad:?}");
    });
}

/// The D2 / #166 close is skipped when the update's base is already the
/// declared record, and the skip changes nothing a caller can observe (the
/// differential above runs the same program with the skip off).
#[test]
fn ground_close_is_skipped_and_changes_nothing() {
    on_big_stack(|| {
        let src = generated()
            .into_iter()
            .find(|(l, _)| l == "record_closes")
            .unwrap()
            .1;
        let (db, ids) = program(vec![parse_named(&src)]);
        let world = World::build(&db);
        let resolved = db.resolve(ids[0]);
        let mut skips = Vec::new();
        for (def, body) in resolved.bodies.iter() {
            let (fast, fast_sum) = drive(&world, &db, *def, body, Mode::Lower, false);
            let n = fast.ground_close_skips;
            let (slow, slow_sum) = drive(&world, &db, *def, body, Mode::Lower, true);
            assert_eq!(slow.ground_close_skips, 0);
            assert_eq!(fast_sum, slow_sum, "{def:?}: the skip changed the result");
            skips.push(n);
        }
        // `update`'s twelve string arms and `step`'s later updates close a
        // base that is already the full record.
        let total: usize = skips.iter().sum();
        assert!(total >= 12, "closes skipped: {skips:?}");
    });
}

/// The unchanged source-faithful Codec.object/getter pipeline at a selected
/// width: a remains open until buildObject; no expected/closed seeding is added.
fn accessor_codec_source(width: usize) -> String {
    let fields: Vec<String> = (0..width).map(|i| format!("f{i} : String")).collect();
    let steps: Vec<String> = (0..width)
        .map(|i| format!("        |> Codec.field \"f{i}\" .f{i} Codec.string"))
        .collect();
    format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Std.Codec as Codec exposing (Codec)\nimport Std.Log exposing (println)\n\n\
         type alias Big =\n    {{ {}\n    }}\n\n\
         bigCodec : Codec Big\nbigCodec =\n    Codec.object Big\n{}\n        |> Codec.buildObject\n\n\
         main =\n    println \"x\"\n",
        fields.join("\n    , "), steps.join("\n"))
}

/// Original-API RED: actual Std.Codec.field consumes compiler-created accessor
/// functions. Measure the existing real field-copy counter before readback
/// (which is itself a deliberate raw Record export), then compare all tables.
#[test]
fn codec_accessor_rows_reduce_real_inference_copies_without_changing_tables() {
    on_big_stack(|| {
        let name = "codec_chain_240";
        let source = accessor_codec_source(240);
        assert!(source.contains("bigCodec : Codec Big"));
        let (db, ids) = program(vec![parse_named(&source)]);
        let world = World::build(&db);
        let resolved = db.resolve(ids[0]);
        let (def, body) = resolved
            .bodies
            .iter()
            .find(|(d, _)| {
                db.def_loc(**d)
                    .is_some_and(|loc| loc.name.as_str() == "bigCodec")
            })
            .expect("actual annotated bigCodec definition");
        let mut runs = Vec::new();
        for no_fast in [false, true] {
            let mut infer = Infer::new(&world, &db)
                .with_self_def(Some(*def))
                .with_inferred(true);
            infer.no_fast_paths = no_fast;
            let result = infer.infer_def_vars(body).expect("codec expression");
            let copies = infer.uf.record_copies_for_test();
            assert!(
                infer.errors.is_empty(),
                "{name}: {:?}",
                infer.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
            let mut summary = format!(
                "vars={} root={} params={:?}",
                infer.uf.var_count(),
                infer.read_back(result.0).render(),
                result
                    .1
                    .into_iter()
                    .map(|v| infer.read_back(v).render())
                    .collect::<Vec<_>>()
            );
            for (e, v) in infer.expr_vars.clone() {
                summary.push_str(&format!("|{e:?}:{}", infer.read_back(v).render()));
            }
            for (l, v) in infer.local_vars.clone() {
                summary.push_str(&format!("|{l:?}:{}", infer.read_back(v).render()));
            }
            summary.push_str(&format!(
                "|bounds={:?}|obligations={:?}",
                infer.inferred_bounds, infer.obligations
            ));
            assert_eq!(compare_drains(&mut infer, &name), None);
            runs.push((copies, summary));
        }
        assert_eq!(
            runs[0].1, runs[1].1,
            "accessor consumption changed inferred tables"
        );
        assert!(
            runs[1].0 >= 120 * 120,
            "fixture did not exercise wide record copying: {}",
            runs[1].0
        );
        assert!(
            runs[0].0 * 2 < runs[1].0,
            "actual Codec.field copies: fast={} reference={}",
            runs[0].0,
            runs[1].0
        );
    });
}

#[test]
fn accessor_quantifier_annotation_and_copied_instance_tables_match_general_path() {
    on_big_stack(|| {
        let src = r#"module Main exposing (main)
import Sky.Core.Prelude exposing (..)
first = .a
poly x =
    let
        get = .a
        annotated : { r | a : Int } -> Int
        annotated v = v.a
    in
    ( get { a = 1, extra = "one" }, get { a = "two", other = 2 }, annotated x )
main = ( first { a = 1, b = 2 }, first { a = "s", c = True }, poly { a = 3, tail = () } )
"#;
        let (db, ids) = program(vec![parse_named(src)]);
        let world = World::build(&db);
        let resolved = db.resolve(ids[0]);
        for (def, body) in resolved.bodies.iter() {
            for no_fast in [false, true] {
                let (infer, _) = drive(&world, &db, *def, body, Mode::Check, no_fast);
                assert!(
                    infer.errors.is_empty(),
                    "quantified accessor must remain accepted: {:?}",
                    infer.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
                );
            }
        }
        let (n, bad) = check_program(&db, &ids, "accessor quantification and annotations");
        assert!(n >= 3);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    });
}

/// Real original-API work RED: keep v4 accessor optimization enabled on BOTH
/// runs, changing only ground-constructor representation in the candidate.
#[test]
fn ground_constructor_tails_reduce_real_codec_occurs_without_changing_tables() {
    on_big_stack(|| {
        let width = 240usize;
        let source = accessor_codec_source(width);
        let (db, ids) = program(vec![parse_named(&source)]);
        let world = World::build(&db);
        let resolved = db.resolve(ids[0]);
        let (def, body) = resolved
            .bodies
            .iter()
            .find(|(d, _)| {
                db.def_loc(**d)
                    .is_some_and(|l| l.name.as_str() == "bigCodec")
            })
            .expect("bigCodec");
        let mut runs = Vec::new();
        // Run 0: ground constructor, bounds on. Run 1: node by node with the
        // occurs check walking whole classes (the work before #350). Run 2:
        // node by node with the occurs bounds (C3b): each fresh tail variable
        // bound to the older arrow chain stops at its first node.
        for run in 0..3 {
            let reference = run > 0;
            crate::unify::FORCE_NO_OCCURS_PRUNE.with(|f| f.set(run == 1));
            let mut infer = Infer::new(&world, &db)
                .with_self_def(Some(*def))
                .with_inferred(true);
            infer.no_ground_constructor = reference;
            // The reference builds every node (#350: a ground sub-tree is
            // frozen too, so it must be off as well).
            infer.no_ground_subtrees = reference;
            assert_eq!(infer.no_ground_constructor, reference);
            let result = infer.infer_def_vars(body).unwrap();
            let occurs = infer.uf.occurs_steps_for_test();
            assert!(
                infer.errors.is_empty(),
                "{:?}",
                infer.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
            let mut out = format!(
                "vars={} root={}",
                infer.uf.var_count(),
                infer.read_back(result.0).render()
            );
            for v in result.1 {
                out.push_str(&format!("|param:{}", infer.read_back(v).render()));
            }
            for (e, v) in infer.expr_vars.clone() {
                out.push_str(&format!("|{e:?}:{}", infer.read_back(v).render()));
            }
            for (l, v) in infer.local_vars.clone() {
                out.push_str(&format!("|{l:?}:{}", infer.read_back(v).render()));
            }
            out.push_str(&format!(
                "|bounds={:?}|obligations={:?}",
                infer.inferred_bounds, infer.obligations
            ));
            assert_eq!(compare_drains(&mut infer, "ground constructor codec"), None);
            crate::unify::FORCE_NO_OCCURS_PRUNE.with(|f| f.set(false));
            runs.push((occurs, out));
        }
        assert_eq!(
            runs[0].1, runs[1].1,
            "ground representation changed actual inference/table output"
        );
        assert_eq!(
            runs[2].1, runs[1].1,
            "occurs bounds changed actual inference/table output"
        );
        // The bounds make the node-by-node codec linear in its width.
        assert!(
            runs[2].0 <= 40 * width as u64,
            "occurs bounds, node by node: {} steps for {width} fields",
            runs[2].0
        );
        // Even ignoring the wide record result, repeated remaining function
        // tails alone visit at least the triangular number of arrow nodes.
        assert!(
            runs[1].0 >= (width * (width - 1) / 2) as u64,
            "real constructor-tail premise: {}",
            runs[1].0
        );
        assert!(
            runs[0].0 * 2 < runs[1].0,
            "real Codec tail occurs: fast={} reference={}",
            runs[0].0,
            runs[1].0
        );
    });
}

/// #350 cause 1 (P3) RED: a scheme's maximal ground sub-trees are frozen
/// descriptor instances, whatever their shape (a record, an application, a
/// tuple, a function), not only a record constructor's function type. The
/// instance keeps the node-by-node ids and reads back to the same type.
#[test]
fn instantiated_ground_subtrees_of_any_shape_are_frozen() {
    on_big_stack(|| {
        let (db, _) = stdlib_db();
        let world = World::build(&db);
        let app = |n: &str, xs: Vec<Ty>| Ty::App(Name::new(n), xs);
        let record = Ty::Record(
            (0..60)
                .map(|i| {
                    let t = match i % 3 {
                        0 => app("String", vec![]),
                        1 => app("List", vec![app("Int", vec![])]),
                        _ => Ty::Tuple(vec![app("Int", vec![]), Ty::Unit]),
                    };
                    (Name::new(&format!("f{i:02}")), t)
                })
                .collect(),
            None,
        );
        // `a -> Model -> ( Model, List String )`: `Model -> ( … )` is
        // ground, the whole type is not.
        let ty = Ty::Fun(
            Box::new(Ty::Var(Name::new("a"))),
            Box::new(Ty::Fun(
                Box::new(record.clone()),
                Box::new(Ty::Tuple(vec![
                    record.clone(),
                    app("List", vec![app("String", vec![])]),
                ])),
            )),
        );
        let scheme = Scheme {
            vars: vec![Name::new("a")],
            ty: ty.clone(),
        };
        let mut inf = Infer::new(&world, &db);
        let v = inf.instantiate(&scheme);
        let vars = inf.uf.var_count();
        let frozen = inf.uf.frozen_slots_for_test();
        // One frozen instance of `Model -> ( Model, List String )`: two
        // copies of the record (the record, 20 `String`, 20 `List Int` of 2
        // nodes, 20 `( Int, () )` of 3: 121 nodes each), the `List String`
        // (2), the tuple and the arrow. Only `a` and the outer arrow are not.
        assert_eq!(frozen, 2 * 121 + 2 + 2, "frozen slots of {vars}");
        assert_eq!(vars, frozen + 2);
        let back = inf.read_back(v).render();
        let mut want = ty;
        if let Ty::Fun(a, _) = &mut want {
            **a = Ty::Var(Name::new("t0"));
        }
        assert_eq!(back, want.render());
        let mut eager = Infer::new(&world, &db);
        eager.no_ground_subtrees = true;
        let e = eager.instantiate(&scheme);
        assert_eq!(eager.uf.frozen_slots_for_test(), 0);
        assert_eq!(eager.uf.var_count(), vars, "the same ids");
        assert_eq!(eager.read_back(e).render(), back);
    });
}

#[test]
fn ground_constructor_namespaces_generics_and_bad_arguments_keep_checker_results() {
    on_big_stack(|| {
        let a = r#"module A exposing (..)
type Color = Red
type alias Row = { color : Color, count : Int }
type alias Box a = { value : a }
"#;
        let b = r#"module B exposing (..)
type Color = Blue
type alias Row = { color : Color, count : Int }
"#;
        let main = r#"module Main exposing (main)
import Sky.Core.Prelude exposing (..)
import A
import B
good = ( A.Row A.Red 1, B.Row B.Blue 2, A.Box "x" )
bad = A.Row B.Blue 1
main = good
"#;
        let (db, ids) = program(vec![parse_named(a), parse_named(b), parse_named(main)]);
        let world = World::build(&db);
        let resolved = db.resolve(ids[2]);
        let mut saw = (false, false);
        for (def, body) in resolved.bodies.iter() {
            let name = db.def_loc(*def).unwrap().name;
            let (fast, fs) = drive(&world, &db, *def, body, Mode::Check, false);
            let (_, ss) = drive(&world, &db, *def, body, Mode::Check, true);
            assert_eq!(fs, ss, "{}", name.as_str());
            if name.as_str() == "good" {
                assert!(fast.errors.is_empty());
                saw.0 = true;
            }
            if name.as_str() == "bad" {
                assert!(!fast.errors.is_empty());
                saw.1 = true;
            }
        }
        assert_eq!(saw, (true, true));
        let (n, bad) = check_program(&db, &ids, "ground constructor namespace/generic/error");
        assert!(n >= 3);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    });
}

#[test]
fn owned_pipeline_directions_hofs_errors_numeric_and_all_tables_match_reference() {
    on_big_stack(|| {
        let src = r#"module Main exposing (main)
import Sky.Core.Prelude exposing (..)
mkPipeRecord x = { value = x, keep = True }
readPipeValue r = r.value
callPipeFn f x = x |> f
numberPipe : number -> number
numberPipe x = x |> (\v -> v + 1)
goodForward = mkPipeRecord 1 |> readPipeValue
goodBackward = readPipeValue <| mkPipeRecord 2
goodHigher = callPipeFn (\x -> mkPipeRecord x |> readPipeValue) 3
goodFloat = numberPipe 1.5
badForward = "s" |> (\x -> x + 1)
badBackward = (\x -> x + 1) <| "s"
main = ( goodForward, goodBackward, goodHigher )
"#;
        let (db, ids) = program(vec![parse_named(src)]);
        let world = World::build(&db);
        let resolved = db.resolve(ids[0]);
        let mut saw_good = 0;
        let mut saw_bad = 0;
        for (def, body) in resolved.bodies.iter() {
            let name = db.def_loc(*def).unwrap().name;
            for mode in [Mode::Lower, Mode::Tooling, Mode::Check] {
                let (mut fast, fs) = drive(&world, &db, *def, body, mode, false);
                let (_, rs) = drive(&world, &db, *def, body, mode, true);
                assert_eq!(fs, rs, "{}", name.as_str());
                assert_eq!(compare_drains(&mut fast, name.as_str()), None);
                if matches!(mode, Mode::Check) {
                    if name.as_str().starts_with("good") {
                        assert!(fast.errors.is_empty());
                        saw_good += 1;
                    }
                    if name.as_str().starts_with("bad") {
                        assert!(!fast.errors.is_empty());
                        saw_bad += 1;
                    }
                }
            }
            let fast = crate::numeric::compute_numeric_elaboration(&world, &db, ids[0], *def, body);
            struct Reset(bool);
            impl Drop for Reset {
                fn drop(&mut self) {
                    FORCE_GENERAL_PATHS.with(|f| f.set(self.0));
                }
            }
            let reset = Reset(FORCE_GENERAL_PATHS.with(|f| f.replace(true)));
            let reference =
                crate::numeric::compute_numeric_elaboration(&world, &db, ids[0], *def, body);
            drop(reset);
            assert_eq!(fast, reference, "numeric {}", name.as_str());
        }
        assert_eq!((saw_good, saw_bad), (4, 2));
    });
}

/// The program of the #350 C2 tests: a `Model` of `n` fields and `k`
/// distinct signatures `outJ : Model -> { outJ : String }`, each inlining
/// `Model`.
fn distinct_sig_program(n: usize, k: usize) -> String {
    let fields: Vec<String> = (0..n).map(|i| format!("f{i} : String")).collect();
    let mut defs = String::new();
    for j in 0..k {
        defs.push_str(&format!(
            "out{j} : Model -> {{ out{j} : String }}\nout{j} m =\n    {{ out{j} = m.f0 }}\n\n\n"
        ));
    }
    format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\n\n\
         type alias Model =\n    {{ {}\n    }}\n\n\n{defs}main =\n    println \"x\"\n",
        fields.join("\n    , ")
    )
}

/// #350 C2 RED then GREEN: one inference run instantiates K distinct
/// `Model -> { outK : String }` signatures. The descriptors share one
/// `Model`, so the descriptor nodes allocated are linear in N + K, not
/// N × K (the flat descriptor of before expanded `Model` once per
/// signature). Inside a `ground_shape_scope`, a second run allocates none.
/// Every instance reads back as the node-by-node build.
#[test]
fn distinct_signatures_share_one_model_descriptor() {
    on_big_stack(|| {
        for (n, k) in [(30, 30), (60, 60)] {
            let (db, ids) = program(vec![parse_named(&distinct_sig_program(n, k))]);
            let world = World::build(&db);
            let resolved = db.resolve(ids[0]);
            let mut sigs: Vec<DefId> = resolved
                .top_defs
                .iter()
                .filter(|td| td.name.as_str().starts_with("out"))
                .map(|td| td.def)
                .collect();
            sigs.sort();
            sigs.dedup();
            assert_eq!(sigs.len(), k);
            let probe = || crate::unify::SHAPE_NODES_PROBE.with(|c| c.get());
            let mut inf = Infer::new(&world, &db);
            let before = probe();
            let vars: Vec<TyVarId> = sigs
                .iter()
                .map(|d| inf.instantiate_sig(world.value_sigs().get(d).unwrap(), false))
                .collect();
            let allocated = probe() - before;
            assert!(
                allocated <= 4 * (n + k) as u64,
                "N={n} K={k}: {allocated} descriptor payload units (bound {})",
                4 * (n + k)
            );
            // The reference: every node built one by one.
            let mut eager = Infer::new(&world, &db);
            eager.no_ground_subtrees = true;
            for (d, v) in sigs.iter().zip(&vars) {
                let e = eager.instantiate_sig(world.value_sigs().get(d).unwrap(), false);
                assert_eq!(inf.read_back(*v).render(), eager.read_back(e).render());
            }
            assert_eq!(inf.uf.var_count(), eager.uf.var_count(), "the same ids");
            // One scope: the second run builds nothing.
            let _scope = crate::ground_shape_scope(&world);
            for run in 0..2 {
                let mut inf = Infer::new(&world, &db);
                let before = probe();
                for d in &sigs {
                    inf.instantiate_sig(world.value_sigs().get(d).unwrap(), false);
                }
                let allocated = probe() - before;
                if run == 1 {
                    assert_eq!(allocated, 0, "a scope builds each descriptor once");
                }
            }
        }
    });
}

/// #350 C2: an alias chain that doubles at each step (`T1 = ( T0, T0 )`,
/// …, `T18`) is checked with no panic and no allocation of its expanded
/// size (a descriptor of 19 nodes for a signature of about 2^20 nodes, just
/// under the expansion limit, `sig::MAX_EXPANDED_NODES`). Used so often
/// that its frozen ids would pass the id limit, a use is a diagnostic, not
/// the `type-variable ID limit exceeded` panic, and ordinary variables
/// still have ids.
#[test]
fn an_alias_doubling_chain_is_a_diagnostic_not_a_panic() {
    on_big_stack(|| {
        let k = 18;
        let mut src = String::from(
            "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
             import Std.Log exposing (println)\n\ntype alias T0 =\n    Int\n\n\n",
        );
        for i in 1..=k {
            src.push_str(&format!(
                "type alias T{i} =\n    ( T{}, T{} )\n\n\n",
                i - 1,
                i - 1
            ));
        }
        src.push_str(&format!(
            "g : T{k} -> T{k}\ng x =\n    x\n\n\nh x =\n    case g x of\n        ( a, _ ) ->\n            a\n\n\nmain =\n    println \"x\"\n"
        ));
        let (db, ids) = program(vec![parse_named(&src)]);
        // One use fits: the program checks, with no error.
        let out = crate::check_modules(&db, &ids);
        assert_eq!(out.type_errors, 0, "{:?}", out.diagnostics);
        // Many uses in one run: refused at the id limit, as a diagnostic.
        let world = World::build(&db);
        let g = db
            .resolve(ids[0])
            .top_defs
            .iter()
            .find(|td| td.name.as_str() == "g")
            .unwrap()
            .def;
        let sig = world.value_sigs().get(&g).unwrap();
        let size = sig.ty().ground() as usize;
        assert!(size > 1 << 19, "the chain expands: {size}");
        let mut inf = Infer::new(&world, &db);
        let uses = (u32::MAX as usize / size) + 2;
        for _ in 0..uses {
            inf.instantiate_sig(sig, false);
        }
        let too_large = inf
            .errors
            .iter()
            .filter(|e| e.message.contains("too large to check"))
            .count();
        assert!(too_large > 0, "no size diagnostic after {uses} uses");
        assert!(
            inf.errors
                .iter()
                .filter(|e| e.message.contains("too large to check"))
                .all(|e| e.message.contains("docs/errors/E2001-type-too-large.md")),
            "the size diagnostic names its error page"
        );
        assert!(too_large < uses, "the early uses fit");
        let v = inf.uf.fresh_flex();
        assert!(v.0 > 0, "ordinary variables still get ids");
    });
}

/// One-shot lowering reads every def straight into one table (#350 C3, F5b).
/// The table it freezes is node for node the table that re-interning each
/// def's own table gives ([`crate::BodyTableIntake::add`], the P3 form), in
/// the same order of defs, and every def holds the same references: the
/// memos of the direct form only skip nodes the table already holds. Checked
/// in DefId order (the lowering's order) and in a shuffled order, on the
/// stdlib, the generated programs and every example's own modules.
#[test]
fn one_shot_numbering_is_the_reintern_numbering() {
    on_big_stack(|| {
        let root = repo_root();
        let mut programs: Vec<(String, SourceDb, Vec<base::ModuleId>)> = Vec::new();
        let (db, ids) = stdlib_db();
        programs.push(("stdlib".into(), db, ids));
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("src").is_dir())
            // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
            // from CI in general, so it is skipped here by name (this crate cannot read
            // xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks this site).
            .filter(|p| !p.ends_with("76-ai-shell-command"))
            .collect();
        dirs.sort();
        for d in &dirs {
            let (db, ids) = program(crate::reject_corpus::load_dir(&d.join("src"), "src"));
            programs.push((
                d.file_name().unwrap().to_string_lossy().to_string(),
                db,
                ids,
            ));
        }
        for (label, src) in generated() {
            let (db, ids) = program(vec![parse_named(&src)]);
            programs.push((label, db, ids));
        }
        let mut checked = 0usize;
        let mut bad = Vec::new();
        for (label, db, ids) in &programs {
            let world = World::build(db);
            // Each def with a body, and whether it has a bind line.
            let mut defs: Vec<(base::ModuleId, DefId, bool)> = Vec::new();
            for &m in ids {
                for (d, b) in db.resolve(m).bodies.iter() {
                    defs.push((m, *d, crate::bind::body_has_bind(b)));
                }
            }
            defs.sort_by_key(|(_, d, _)| *d);
            let mut shuffled = defs.clone();
            let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ defs.len() as u64;
            for i in (1..shuffled.len()).rev() {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                shuffled.swap(i, (seed >> 33) as usize % (i + 1));
            }
            for (order, list) in [("DefId", &defs), ("shuffled", &shuffled)] {
                let elab = |m: base::ModuleId, d: DefId, bind: bool| {
                    bind.then(|| crate::compute_bind_elaboration(&world, db, m, d))
                };
                // The reference: each def's own table, re-interned.
                let mut reintern = crate::BodyTableIntake::new();
                {
                    let _scope = crate::ground_shape_scope(&world);
                    for &(m, d, bind) in list.iter() {
                        let e = elab(m, d, bind);
                        let own =
                            crate::compute_body_types_transient(&world, None, e.as_ref(), db, m, d);
                        reintern.add(own);
                    }
                }
                // The one-shot form: read straight into one table.
                let mut direct = crate::BodyTableIntake::new();
                {
                    let _scope = crate::ground_shape_scope(&world);
                    for &(m, d, bind) in list.iter() {
                        let e = elab(m, d, bind);
                        crate::compute_body_types_into(
                            &world,
                            None,
                            e.as_ref(),
                            db,
                            m,
                            d,
                            &mut direct,
                        );
                    }
                }
                let a = reintern.freeze();
                let b = direct.freeze();
                if a.len() != b.len() {
                    bad.push(format!(
                        "{label} ({order}): {} vs {} defs",
                        a.len(),
                        b.len()
                    ));
                    continue;
                }
                if let (Some(x), Some(y)) = (a.first(), b.first()) {
                    if x.table() != y.table() {
                        bad.push(format!(
                            "{label} ({order}): tables differ ({} vs {} nodes)",
                            x.table().node_count(),
                            y.table().node_count()
                        ));
                        continue;
                    }
                }
                for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                    if x.refs_for_test() != y.refs_for_test() {
                        bad.push(format!(
                            "{label} ({order}): def {:?} refs differ",
                            list[i].1
                        ));
                    }
                }
                checked += list.len();
            }
        }
        assert!(checked > 2000, "defs checked: {checked}");
        assert!(
            bad.is_empty(),
            "{} differences:\n{}",
            bad.len(),
            bad.join("\n")
        );
    });
}

/// An alias chain that triples at each step (`T1 = ( T0, T0, T0 )`, …) is
/// a diagnostic wherever a type names it: an annotation, a let annotation,
/// a union constructor's argument and a record alias's field. It must never
/// build its expanded tree (here about 0.8 million nodes per `T12`, so each
/// use, which names it twice, is over the limit; a longer chain would not
/// fit in memory at all). Each use is an
/// `[E2001]` "too large to check" error naming the limit, and checking
/// stays within a small budget.
#[test]
fn an_alias_tripling_chain_is_a_diagnostic_wherever_it_is_named() {
    on_big_stack(|| {
        // 12 steps: about 0.8 million nodes per name; 30 steps: about 10^14,
        // which no machine could build.
        for k in [12, 30] {
            let mut src = String::from(
                "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
             import Std.Log exposing (println)\n\ntype alias T0 =\n    Int\n\n\n",
            );
            for i in 1..=k {
                let p = i - 1;
                src.push_str(&format!(
                    "type alias T{i} =\n    ( T{p}, T{p}, T{p} )\n\n\n"
                ));
            }
            src.push_str(&format!(
            "type Wrap\n    = Wrap ( T{k}, T{k} )\n\n\n\
             type alias Holder =\n    {{ held : T{k}, more : T{k} }}\n\n\n\
             g : T{k} -> T{k}\ng x =\n    x\n\n\n\
             h n =\n    let\n        y : ( T{k}, T{k} )\n        y =\n            n\n    in\n    y\n\n\n\
             main =\n    println \"x\"\n"
        ));
            let started = std::time::Instant::now();
            let (db, ids) = program(vec![parse_named(&src)]);
            let out = crate::check_modules(&db, &ids);
            let too_large: Vec<&diagnostics::Diagnostic> = out
                .diagnostics
                .iter()
                .filter(|d| d.message.contains("too large to check"))
                .collect();
            assert!(
                too_large
                    .iter()
                    .all(|d| d.message.contains("docs/errors/E2001-type-too-large.md")),
                "the size diagnostic names its error page"
            );
            assert!(
                too_large.len() >= 4,
                "each use of the chain is a diagnostic (annotation, let annotation, \
             union constructor, record alias): {:?}",
                out.diagnostics
                    .iter()
                    .map(|d| d.message.as_str())
                    .collect::<Vec<_>>()
            );
            assert!(too_large.iter().all(|d| d.code.0 == "E2001"));
            assert!(out.type_errors >= 4, "the program does not check");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "checking took {:?}",
                started.elapsed()
            );
        }
    });
}

/// An alias deeper than 40 levels in a type is expanded like any other.
/// The expander used to stop at depth 40 and leave the alias name in the
/// type, so a record value at that depth was a false `record vs P` error
/// (and a lowering that read the name as a nominal type). The node limit
/// and the cycle guard now bound the expansion instead.
#[test]
fn an_alias_deeper_than_forty_levels_is_expanded() {
    on_big_stack(|| {
        let n = 45;
        let mut ty = String::from("P");
        let mut val = String::from("{ x = 1 }");
        for _ in 0..n {
            ty = format!("List ({ty})");
            val = format!("[ {val} ]");
        }
        let src = format!(
            "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n\n\
             type alias P =\n    {{ x : Int }}\n\n\n\
             deep : {ty}\ndeep =\n    {val}\n\n\n\
             main =\n    println \"ok\"\n"
        );
        let (db, ids) = program(vec![parse_named(&src)]);
        let out = crate::check_modules(&db, &ids);
        assert_eq!(
            out.type_errors,
            0,
            "{:?}",
            out.diagnostics
                .iter()
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>()
        );
    });
}

/// A recursive alias still ends: it is `[E1016]` from name resolution, and
/// the expanders leave the alias that meets itself unexpanded.
#[test]
fn a_recursive_alias_does_not_hang_the_expansion() {
    on_big_stack(|| {
        let src = "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n\n\
                   type alias Node =\n    { next : List Node }\n\n\n\
                   f : Node -> Int\nf n =\n    1\n\n\n\
                   main =\n    println \"ok\"\n";
        let (db, ids) = program(vec![parse_named(src)]);
        let world = World::build(&db);
        assert!(!world.value_sigs().is_empty());
        let out = crate::check_modules(&db, &ids);
        assert!(
            out.diagnostics.iter().any(|d| d.code.0 == "E1016"),
            "{:?}",
            out.diagnostics
                .iter()
                .map(|d| (d.code.0.as_str(), d.message.as_str()))
                .collect::<Vec<_>>()
        );
    });
}
