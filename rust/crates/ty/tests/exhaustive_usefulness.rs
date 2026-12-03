//! v0.32.6: exhaustiveness is Maranget usefulness over the whole pattern
//! matrix (`ty::usefulness`), not a check of the arm heads.
//!
//! * `[E3001]` names a missing value (a witness) in its message and label.
//! * A union's members come from the constructor's resolved union
//!   (`CtorRef::type_`, doc 13 D1): two same-named unions in two modules are
//!   two signatures.
//!
//! The reject and accept corpora hold the single-module programs
//! (`tests/reject/corpus/case_*.sky`, `tests/accept/case_*.sky`).

use std::path::PathBuf;
use ty::reject_corpus::{evaluate_modules, load_stdlib};

fn root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

/// The `[E3001]` diagnostics of a one-module program.
fn e3001(main: &str) -> Vec<diagnostics::Diagnostic> {
    let stdlib = load_stdlib(&root());
    let mut db = hir::SourceDb::new();
    for (n, parse) in &stdlib {
        db.add_module(n, parse.clone());
    }
    let mid = db.add_module("Main", syntax::parse(main, base::FileId(1)));
    ty::check_modules(&db, &[mid])
        .diagnostics
        .into_iter()
        .filter(|d| d.code.0 == "E3001")
        .collect()
}

const HEAD: &str = "module Main exposing (main)\n\n\
    import Sky.Core.Prelude exposing (..)\n\
    import Std.Log exposing (println)\n\n\n";

#[test]
fn the_message_and_label_name_the_missing_nested_value() {
    let src = format!(
        "{HEAD}describe : Result String (Maybe Int) -> String\ndescribe r =\n    \
         case r of\n        Ok (Just v) ->\n            String.fromInt v\n\n        \
         Err e ->\n            e\n\n\nmain =\n    println (describe (Ok Nothing))\n"
    );
    let ds = e3001(&src);
    assert_eq!(ds.len(), 1, "{ds:#?}");
    assert!(
        ds[0].message.contains("missing: Ok Nothing"),
        "{}",
        ds[0].message
    );
    assert!(
        ds[0].labels[0].message.contains("`Ok Nothing`"),
        "{:?}",
        ds[0].labels
    );
    assert!(ds[0].message.contains("`_ ->`"), "{}", ds[0].message);
}

#[test]
fn a_msg_page_pair_names_the_missing_pair() {
    let src = format!(
        "{HEAD}type Msg\n    = Save\n    | Cancel\n\n\ntype Page\n    = Home\n    | Settings\n\n\n\
         go : Msg -> Page -> Int\ngo msg page =\n    case ( msg, page ) of\n        \
         ( Save, Home ) ->\n            1\n\n        ( Cancel, _ ) ->\n            2\n\n\n\
         main =\n    println (String.fromInt (go Save Home))\n"
    );
    let ds = e3001(&src);
    assert_eq!(ds.len(), 1, "{ds:#?}");
    assert!(
        ds[0].message.contains("missing: ( Save, Settings )"),
        "{}",
        ds[0].message
    );
}

#[test]
fn a_binder_names_what_it_does_not_match() {
    let src = format!(
        "{HEAD}first : ( Maybe Int, Int ) -> Int\nfirst ( Just a, _ ) =\n    a\n\n\n\
         main =\n    println (String.fromInt (first ( Just 1, 2 )))\n"
    );
    let ds = e3001(&src);
    assert_eq!(ds.len(), 1, "{ds:#?}");
    assert!(
        ds[0].message.contains("`( Nothing, _ )`"),
        "{}",
        ds[0].message
    );
}

#[test]
fn the_error_details_open_union_hint_is_kept() {
    let src = "module Main exposing (main)\n\n\
        import Sky.Core.Prelude exposing (..)\n\
        import Sky.Core.Error as Error exposing (Error(..), ErrorDetails(..))\n\
        import Std.Log exposing (println)\n\n\n\
        name : ErrorDetails -> String\nname d =\n    case d of\n        \
        FfiPanic _ ->\n            \"a\"\n\n        TypeMismatch _ ->\n            \"b\"\n\n        \
        HttpStatus _ ->\n            \"c\"\n\n        JsonDecode _ ->\n            \"d\"\n\n        \
        Custom _ ->\n            \"e\"\n\n\nmain =\n    println \"x\"\n";
    let ds = e3001(src);
    assert_eq!(ds.len(), 1, "{ds:#?}");
    assert!(
        ds[0]
            .suggestion
            .as_deref()
            .is_some_and(|s| s.contains("gained `Domain DomainFailure`")),
        "{:?}",
        ds[0].suggestion
    );
}

/// Two modules each declare a `Msg`, with different members. Each `case` is
/// checked against its own union (the constructor's `CtorRef::type_`), never
/// a by-name table: B's full match is accepted, A's partial one is not.
#[test]
fn two_same_named_unions_in_two_modules_are_two_signatures() {
    let stdlib = load_stdlib(&root());
    let a = "module A exposing (Msg(..), name)\n\nimport Sky.Core.Prelude exposing (..)\n\n\n\
             type Msg\n    = Open\n    | Close\n    | Reset\n\n\n\
             name : Msg -> String\nname m =\n    case m of\n        Open ->\n            \"o\"\n\n        \
             Close ->\n            \"c\"\n\n        Reset ->\n            \"r\"\n";
    let b = "module B exposing (Msg(..), name)\n\nimport Sky.Core.Prelude exposing (..)\n\n\n\
             type Msg\n    = Open\n    | Close\n\n\n\
             name : Msg -> String\nname m =\n    case m of\n        Open ->\n            \"o\"\n\n        \
             Close ->\n            \"c\"\n";
    let main = "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
                import Std.Log exposing (println)\nimport A\nimport B\n\n\n\
                main =\n    println (A.name A.Open ++ B.name B.Close)\n";
    let modules = |a: &str| {
        vec![
            ("A".to_string(), a.to_string()),
            ("B".to_string(), b.to_string()),
            ("Main".to_string(), main.to_string()),
        ]
    };
    let ok = evaluate_modules("two_msgs", &modules(a), &stdlib);
    assert!(
        !ok.rejected(),
        "both full matches must be accepted: {:?} {}",
        ok.observed_codes,
        ok.first_msg
    );
    // A's match without `Reset`: covered by B's two members, missing in A's.
    let partial = a.replace("\n\n        Reset ->\n            \"r\"", "");
    let bad = evaluate_modules("two_msgs_partial", &modules(&partial), &stdlib);
    assert!(
        bad.observed_codes.iter().any(|c| c == "E3001") && bad.first_msg.contains("Reset"),
        "A's partial match must be [E3001] naming `Reset`: {:?} {}",
        bad.observed_codes,
        bad.first_msg
    );
}
