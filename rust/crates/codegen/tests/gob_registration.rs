//! L10a codegen coverage: `emit_program` must emit the whole-binary
//! `func init(){ rt.RegisterSkyGobTypes([]any{…}) }` boot registration so that
//! EVERY process (encoder and, after a restart, a fresh decoder) registers the
//! concrete Sky record/ADT types with gob. Without this a type that only ever
//! lives in an `any`-typed Model field decodes-fails after a restart (see
//! runtime-go/rt/live_store_restart_test.go for the cross-process runtime
//! proof). This test locks the emission side so a codegen regression can't
//! silently drop it.

use codegen::emit_program;
use lower::ir::{GoItem, GoTy, GoTypeDef, Prim};

#[test]
fn emits_register_sky_gob_types_for_record_struct() {
    let items = vec![GoItem::Type(
        "Model_R".into(),
        GoTypeDef::Struct(vec![("Count".into(), GoTy::Bare(Prim::Int))]),
    )];
    let out = emit_program(&items, false);
    assert!(
        out.contains("rt.RegisterSkyGobTypes("),
        "codegen must emit the boot gob registration; got:\n{out}"
    );
    assert!(
        out.contains("func init() { rt.RegisterSkyGobTypes([]any{Model_R{}}) }"),
        "record struct must be in the whole-binary gob list; got:\n{out}"
    );
}

#[test]
fn emits_register_for_adt_variant_structs() {
    // An ADT lowers to a sealed interface + one `Name_<Ctor>_V` struct per
    // variant; each variant struct must be gob-registered at boot.
    let items = vec![GoItem::Type(
        "Msg".into(),
        GoTypeDef::SealedIface(vec![
            ("Increment".into(), 0, vec![]),
            ("SetName".into(), 1, vec![GoTy::Bare(Prim::Str)]),
        ]),
    )];
    let out = emit_program(&items, false);
    assert!(
        out.contains("rt.RegisterSkyGobTypes("),
        "missing boot registration:\n{out}"
    );
    assert!(
        out.contains("Msg_Increment_V{}"),
        "missing nullary variant:\n{out}"
    );
    assert!(
        out.contains("Msg_SetName_V{}"),
        "missing payload variant:\n{out}"
    );
}

#[test]
fn skips_generic_record_structs_in_gob_list() {
    // A generic record (`Foo_R[T1]`) can't be zero-valued without type args, so
    // it must NOT appear in the list. With ONLY a generic struct present there
    // are no registrable types → no init line is emitted at all.
    let items = vec![GoItem::Type(
        "Cfg_R[T1]".into(),
        GoTypeDef::Struct(vec![("OnSubmit".into(), GoTy::Any)]),
    )];
    let out = emit_program(&items, false);
    assert!(
        !out.contains("Cfg_R[T1]{}"),
        "generic struct must be skipped (can't zero-value); got:\n{out}"
    );
    assert!(
        !out.contains("rt.RegisterSkyGobTypes("),
        "with only a generic struct, no gob init line should be emitted; got:\n{out}"
    );
}

/// A `rt.SkyADT` ADT (every stdlib ADT) keeps its payload in `Fields []any`, so
/// the payload's Go type is behind an interface. `Std.I18n.Text`'s
/// `[]rt.T3[string, string, string]` is an unnamed slice: without a boot entry
/// a restarted process cannot decode a stored session that holds one
/// (runtime-go/rt/live_store_adt_container_gob_test.go).
#[test]
fn emits_register_for_sky_adt_container_payloads() {
    let s = || GoTy::Bare(Prim::Str);
    let items = vec![
        GoItem::Type(
            "Main_Model_R".into(),
            GoTypeDef::Struct(vec![(
                "T".into(),
                GoTy::Named("Std_I18n_Text".into(), vec![]),
            )]),
        ),
        // Std.I18n.Text = Text__Message String (List ( String, String, String ))
        //               | Text__Verbatim String
        GoItem::Type(
            "Std_I18n_Text".into(),
            GoTypeDef::AdtAlias(vec![
                s(),
                GoTy::Slice(Box::new(GoTy::Tuple(vec![s(), s(), s()]))),
                s(),
            ]),
        ),
        // Std.I18n.Overrides = Overrides__Internal (List ( String, String, String ))
        GoItem::Type(
            "Std_I18n_Overrides".into(),
            GoTypeDef::AdtAlias(vec![GoTy::Slice(Box::new(GoTy::Tuple(vec![
                s(),
                s(),
                s(),
            ])))]),
        ),
        // A Dict payload (`rt.SkyDict[V]`), an rt generic, and payloads that are NOT listed: a
        // type parameter, a function, a plain named type, any.
        GoItem::Type(
            "Std_Other".into(),
            GoTypeDef::AdtAlias(vec![
                GoTy::Map(Box::new(s()), Box::new(GoTy::Bare(Prim::Int))),
                GoTy::Named("rt.SkyMaybe".into(), vec![s()]),
                GoTy::Slice(Box::new(GoTy::TyVar("T1".into()))),
                GoTy::Func(vec![s()], Box::new(s())),
                GoTy::Named("Std_Decimal_Decimal".into(), vec![]),
                GoTy::Any,
            ]),
        ),
        GoItem::Type(
            "Main_Color".into(),
            GoTypeDef::IotaEnum(vec!["Red".into(), "Green".into()]),
        ),
    ];
    let out = emit_program(&items, false);
    let line = out
        .lines()
        .find(|l| l.contains("rt.RegisterSkyGobTypes("))
        .unwrap_or_else(|| panic!("missing boot registration:\n{out}"));
    assert_eq!(
        line,
        "func init() { rt.RegisterSkyGobTypes([]any{Main_Model_R{}, \
         (*Main_Color)(nil), (*[]rt.T3[string, string, string])(nil), \
         (*rt.SkyDict[int])(nil), (*rt.SkyMaybe[string])(nil)}) }",
        "the SkyADT payload containers (deduped), the enum, and nothing else"
    );
}
