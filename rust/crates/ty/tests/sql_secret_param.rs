//! `[E2022]` (`sql_param_check.rs`, #535): a `Secret` passed as a SQL
//! parameter.
//!
//! `Db.exec`, `Db.query`, `Db.queryDecode`, `Db.unsafeFindWhere` and the
//! `Std.Db.Table` lookups take their parameters at a free type, so HM accepts
//! a `Secret` there. The driver then bound its redacted text, and the
//! statement matched no row and returned `Ok`. The check refuses a `Secret`
//! (or a value that holds one) in a parameter slot, directly, through a `|>`
//! pipeline and through a helper that passes its parameter on to one, and the
//! message names `Secret.reveal` at that one call. The revealed text, and every
//! other parameter type, still type-checks.

use std::path::PathBuf;
use ty::reject_corpus::load_stdlib;

fn root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

fn errors(body: &str) -> Vec<String> {
    let src = format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Secret as Secret exposing (Secret)\n\
         import Sky.Core.Task as Task\n\
         import Std.Crypto.Sign as Sign\n\
         import Std.Db as Db exposing (Db)\n\
         import Std.Db.Decode as DbDecode\n\
         import Std.Db.Table as Table exposing (Table)\n\
         import Std.Log exposing (println)\n\n\n\
         {body}\n\n\n\
         main =\n    println \"ok\"\n"
    );
    let stdlib = load_stdlib(&root());
    let mut db = hir::SourceDb::new();
    for (n, parse) in &stdlib {
        db.add_module(n, parse.clone());
    }
    let mid = db.add_module("Main", syntax::parse(&src, base::FileId(1)));
    let r = ty::check_modules(&db, &[mid]);
    r.diagnostics
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .map(|d| format!("[{}] {}", d.code.0, d.message))
        .collect()
}

fn assert_e2022(body: &str) {
    let e = errors(body);
    assert!(
        e.iter()
            .any(|m| m.starts_with("[E2022]") && m.contains("Secret.reveal")),
        "expected [E2022] naming Secret.reveal, got {e:#?}\n--- program ---\n{body}"
    );
}

fn assert_clean(body: &str) {
    let e = errors(body);
    assert!(
        e.is_empty(),
        "expected no errors, got {e:#?}\n--- program ---\n{body}"
    );
}

#[test]
fn a_secret_in_a_db_parameter_list_is_refused() {
    assert_e2022(
        "markUsed : Db -> Secret -> Task.Task Error Int\n\
         markUsed db tok =\n    Db.exec db \"UPDATE t SET used = 1 WHERE tok = ?\" [ tok ]\n",
    );
    assert_e2022(
        "find : Db -> Secret -> Task.Task Error (List (Dict String String))\n\
         find db tok =\n    Db.query db \"SELECT * FROM t WHERE tok = ?\" [ tok ]\n",
    );
    // A Maybe Secret, and a pipeline.
    assert_e2022(
        "markUsed : Db -> Secret -> Task.Task Error Int\n\
         markUsed db tok =\n    [ Just tok ] |> Db.exec db \"UPDATE t SET used = 1 WHERE tok = ?\"\n",
    );
    assert_e2022(
        "find : Db -> Secret -> Task.Task Error (List (Dict String String))\n\
         find db tok =\n    Db.unsafeFindWhere db \"t\" \"tok = ?\" [ tok ]\n",
    );
}

#[test]
fn a_secret_through_a_helper_is_refused() {
    // A helper whose parameter list reaches Db.exec.
    assert_e2022(
        "run : Db -> String -> List a -> Task.Task Error Int\n\
         run db sql params =\n    Db.exec db sql params\n\n\n\
         markUsed : Db -> Secret -> Task.Task Error Int\n\
         markUsed db tok =\n    run db \"UPDATE t SET used = 1 WHERE tok = ?\" [ tok ]\n",
    );
}

#[test]
fn a_secret_as_a_table_lookup_value_is_refused() {
    assert_e2022(
        "type alias Row =\n    { tok : String }\n\n\n\
         lookup : Db -> Table Row -> Secret -> Task.Task Error (Maybe Row)\n\
         lookup db table tok =\n    Table.findBy db table \"tok\" tok\n",
    );
}

#[test]
fn the_revealed_text_and_other_parameters_type_check() {
    assert_clean(
        "markUsed : Db -> Secret -> Task.Task Error Int\n\
         markUsed db tok =\n    Db.exec db \"UPDATE t SET used = 1 WHERE tok = ?\" [ Secret.reveal tok ]\n",
    );
    assert_clean(
        "run : Db -> String -> List a -> Task.Task Error Int\n\
         run db sql params =\n    Db.exec db sql params\n\n\n\
         count : Db -> Int -> Task.Task Error Int\n\
         count db n =\n    run db \"UPDATE t SET n = ?\" [ Just n ]\n",
    );
}

#[test]
fn every_sink_slot_and_secret_shape_is_refused() {
    // Each SINKS index, and a secret inside a tuple and as a crypto key.
    assert_e2022(
        "find : Db -> Secret -> Task.Task Error (Maybe (Dict String String))\n\
         find db tok =\n    Db.findOneByField db \"t\" \"tok\" tok\n",
    );
    assert_e2022(
        "find : Db -> Secret -> Task.Task Error (List (Dict String String))\n\
         find db tok =\n    Db.findManyByField db \"t\" \"tok\" tok\n",
    );
    assert_e2022(
        "find : Db -> DbDecode.Decoder Int -> Secret -> Task.Task Error (List Int)\n\
         find db dec tok =\n    Db.queryDecode db \"SELECT n FROM t WHERE tok = ?\" [ tok ] dec\n",
    );
    assert_e2022(
        "type alias Row =\n    { tok : String }\n\n\n\
         find : Db -> Table Row -> Secret -> Task.Task Error (List Row)\n\
         find db table tok =\n    Table.select db table \"WHERE tok = ?\" [ tok ]\n",
    );
    assert_e2022(
        "find : Db -> Secret -> Task.Task Error (List (Dict String String))\n\
         find db tok =\n    Db.query db \"SELECT * FROM t WHERE a = ?\" [ ( 1, tok ) ]\n",
    );
    let e = errors(
        "store : Db -> Sign.SecretKey -> Task.Task Error Int\n\
         store db key =\n    Db.exec db \"INSERT INTO keys VALUES (?)\" [ key ]\n",
    );
    // A key has no `Secret.reveal`: the message asks for a sealed value.
    assert!(
        e.iter().any(|m| m.starts_with("[E2022]")
            && m.contains("Sign.SecretKey")
            && m.contains("xchachaSeal")),
        "{e:#?}"
    );
}

#[test]
fn table_writes_a_back_pipeline_and_an_unannotated_helper_are_refused() {
    assert_e2022(
        "type alias Row =\n    { tok : String }\n\n\n\
         change : Db -> Table Row -> Secret -> Row -> Task.Task Error Int\n\
         change db table tok row =\n    Table.update db table \"tok\" tok row\n",
    );
    assert_e2022(
        "type alias Row =\n    { tok : String }\n\n\n\
         drop : Db -> Table Row -> Secret -> Task.Task Error Int\n\
         drop db table tok =\n    Table.delete db table \"tok\" tok\n",
    );
    assert_e2022(
        "markUsed : Db -> Secret -> Task.Task Error Int\n\
         markUsed db tok =\n    Db.exec db \"UPDATE t SET used = 1 WHERE tok = ?\" <| [ tok ]\n",
    );
    // A helper that puts its parameter in the list literal itself.
    assert_e2022(
        "find db tok =\n    Db.query db \"SELECT * FROM t WHERE tok = ?\" [ tok ]\n\n\n\
         lookup : Db -> Secret -> Task.Task Error (List (Dict String String))\n\
         lookup db tok =\n    find db tok\n",
    );
}
