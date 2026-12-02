//! #350 C8: the field declarations of a record alias share one list of the
//! alias's field names.
//!
//! Each `FieldDecl` (the goto-def and hover target of a field) carried its own
//! copy of every field name of its alias, so a record of N fields held N × N
//! names. For the build memory gate's Model (N = 320 fields) that was 2.4 MB
//! of the parent phase's peak, and the phase grew faster than the app. The
//! list is now one `Arc<[Name]>` per alias.

use base::FileId;
use hir::{resolve, SourceDb};
use std::sync::Arc;

#[test]
fn a_record_alias_holds_its_field_names_once() {
    let n = 50;
    let fields: Vec<String> = (0..n).map(|i| format!("f{i} : Int")).collect();
    let src = format!(
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\n\
         type alias Model =\n    {{ {} }}\n\n\
         type alias Pair =\n    {{ left : Int, right : Int }}\n\n\
         main =\n    1\n",
        fields.join(", ")
    );
    let mut db = SourceDb::new();
    db.add_module("Main", syntax::parse(&src, FileId(0)));
    let r = resolve(&db, db.module_by_name("Main").expect("module registered"));
    let model: Vec<_> = r
        .field_decls
        .iter()
        .filter(|f| f.alias.as_str() == "Model")
        .collect();
    assert_eq!(model.len(), n, "one declaration per field");
    let names: Vec<String> = (0..n).map(|i| format!("f{i}")).collect();
    for f in &model {
        assert!(
            Arc::ptr_eq(&f.siblings, &model[0].siblings),
            "field `{}` holds its own copy of the alias's field names",
            f.field.as_str()
        );
        let got: Vec<&str> = f.siblings.iter().map(|s| s.as_str()).collect();
        assert_eq!(got, names, "the siblings are every field name, in order");
    }
    let pair: Vec<_> = r
        .field_decls
        .iter()
        .filter(|f| f.alias.as_str() == "Pair")
        .collect();
    assert_eq!(pair.len(), 2);
    assert!(Arc::ptr_eq(&pair[0].siblings, &pair[1].siblings));
    assert!(
        !Arc::ptr_eq(&pair[0].siblings, &model[0].siblings),
        "each alias has its own list"
    );
}
