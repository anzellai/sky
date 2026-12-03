//! Regression: lowering never emits `nil` for a referenced top-level value it
//! cannot find (v0.25.19), and a name error stops lowering with no internal
//! compiler error under it (v0.32.6).
//!
//! A module listed `decode` in `exposing (…)` without defining it, and a caller
//! wrote `Resp.decode "hi"`. The reference reached lowering as a `Res::Def` with
//! no definition behind it, and `lower_var` fell back to `nil`. `go build`
//! accepted it (`_s := any(nil)`), and the program panicked (`NilDereference`)
//! the first time the call ran.
//!
//! The resolver now rejects that program ([E1015] / [E1001]), so the reference
//! arrives as `Res::Error`. These tests drive lowering DIRECTLY, without the
//! build driver's diagnostic halt (which covers only the app's own modules),
//! as a module outside `check_ids` (the stdlib) reaches it. Lowering reports
//! the `[E1001]` as a hard error and stops: no Go is produced (so no `nil`),
//! and no "internal compiler error … unresolved name reached lowering" line
//! follows the error that already explains it. The ICE stays in `lower_var`
//! for a `Res::Error` that arrives with no reported name error.

use base::FileId;
use hir::SourceDb;

fn assert_name_error_only(out: &lower::LowerOutput, name: &str) -> base::Span {
    assert!(
        !out.errors
            .iter()
            .any(|e| e.message.contains("internal compiler error")),
        "a reported name error must not be followed by an ICE, got {:?}",
        out.errors
    );
    let e1001 = out
        .errors
        .iter()
        .find(|e| e.message.contains("[E1001]") && e.message.contains(name))
        .unwrap_or_else(|| panic!("expected an [E1001] for `{name}`, got {:?}", out.errors));
    assert!(
        out.entry_ok,
        "the driver must report the errors, not a missing `main`"
    );
    assert!(
        out.items.is_empty(),
        "nothing is lowered after a name error"
    );
    e1001.span.expect("a name error carries a span")
}

#[test]
fn dangling_export_is_a_name_error_not_a_nil_or_an_ice() {
    let resp = "module Lib.Resp exposing (decode, other)\n\n\
                other : Int -> Int\nother x =\n    x + 1\n";
    let main = "module Main exposing (main)\n\
                import Lib.Resp as Resp\n\n\
                main =\n    Resp.decode \"hi\"\n";
    let mut db = SourceDb::new();
    db.add_module("Lib.Resp", syntax::parse(resp, FileId(0)));
    let mid = db.add_module("Main", syntax::parse(main, FileId(1)));

    let out = lower::lower_program(&db, mid);
    // The error carries the span of the reference: `Resp.decode` in `Main`
    // (the file parsed as FileId(1)), so `sky check --format json` can give it
    // a file and a range.
    let sp = assert_name_error_only(&out, "Resp.decode");
    assert_eq!(sp.file, FileId(1), "{sp:?}");
    let at = main.find("Resp.decode").unwrap() as u32;
    assert!(
        sp.range.0 <= at && at < sp.range.1,
        "the span covers the reference: {sp:?}, reference at {at}"
    );
}

#[test]
fn undefined_name_in_a_stdlib_module_stops_without_an_ice() {
    // A stdlib module whose body uses a name nothing defines. The stdlib is
    // not in the build's `check_ids`, so the driver's `[E1xxx]` halt does not
    // see it and the error surfaces from lowering.
    let widget = "module Std.Widget exposing (label)\n\n\
                  label : Int -> Int\nlabel n =\n    missingHelper n\n";
    let main = "module Main exposing (main)\n\
                import Std.Widget as Widget\n\n\
                main =\n    Widget.label 1\n";
    let mut db = SourceDb::new();
    db.add_module("Std.Widget", syntax::parse(widget, FileId(0)));
    let mid = db.add_module("Main", syntax::parse(main, FileId(1)));

    let out = lower::lower_program(&db, mid);
    let sp = assert_name_error_only(&out, "missingHelper");
    assert_eq!(sp.file, FileId(0), "{sp:?}");
    assert_eq!(
        out.errors.len(),
        1,
        "one error, the [E1001]: {:?}",
        out.errors
    );
}
