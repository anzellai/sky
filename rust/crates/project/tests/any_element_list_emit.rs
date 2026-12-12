//! #230: a list whose Go type is `[]any` (here `List Json.Encode.Value`, and
//! the list of an erased polymorphic def, doc 14 R12) is still an exact Go
//! type, so `List.map` with a callback that takes `any`, `List.reverse` and
//! `List.length` go to their typed twins instantiated at `any`
//! (`rt.List_mapT[any, B]`, `rt.List_reverseT[any]`, `rt.List_lengthT[any]`)
//! and the call site no longer narrows the erased result back (doc 14 R5,
//! lever §5.3, `slice_elem_exact` and `list_hof_typed`). Since #229 the
//! annotated `polyRev : List a -> List a` is a Go generic (R12, lever §5.5)
//! and its twin is instantiated at its own type parameter, `[T1]`.
//! `runtime-go/rt/kernel_twins_test.go` (TestListTwinsAtAnyElementMatchErased)
//! checks each twin at `any` against its erased kernel. The negative control
//! is a list read from an open record (`openItems`, R10 / R11): its Go type is
//! `any`, not a slice, so the erased call stays.

use project::emit_example_source;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(
            dir.pop(),
            "could not locate repo root (no sky-stdlib ancestor)"
        );
    }
}

fn emit(tag: &str, main: &str) -> String {
    let uniq = format!(
        "sky-anylist-emit-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"anylist-emit\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let out = emit_example_source(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    out.unwrap_or_else(|e| panic!("emit failed: {e}"))
}

/// The emitted Go function `name`, from its `func` line to the next top-level
/// declaration.
fn func_body<'a>(src: &'a str, name: &str) -> &'a str {
    let start = src
        .find(&format!("func {name}("))
        .or_else(|| src.find(&format!("func {name}[")))
        .unwrap_or_else(|| panic!("{name} is emitted:\n{src}"));
    let rest = &src[start..];
    let end = rest[1..]
        .find("\nfunc ")
        .or_else(|| rest[1..].find("\nvar "))
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    &rest[..end]
}

const PROGRAM: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Json.Encode as Encode exposing (Value)
import Std.Log exposing (println)


texts : List Value -> List String
texts vs =
    List.map (\v -> Encode.encode 0 v) vs


backwards : List Value -> List Value
backwards vs =
    List.reverse vs


count : List Value -> Int
count vs =
    List.length vs


kernelCallback : List Value -> List String
kernelCallback vs =
    List.map (Encode.encode 0) vs


polyRev : List a -> List a
polyRev xs =
    List.reverse xs


openItems : { r | items : List Int } -> List Int
openItems rec =
    List.reverse rec.items


main =
    let
        vs =
            [ Encode.int 1, Encode.string "a" ]
    in
    println (String.join "," (polyRev (texts (backwards (polyRev vs)))) ++ String.fromInt (count vs + List.length (openItems { items = [ 1 ], other = 2 })) ++ String.join "," (kernelCallback vs))
"#;

#[test]
fn any_element_lists_use_their_typed_twins() {
    let src = emit("anylist", PROGRAM);
    for (f, twin) in [
        ("Main_texts", "rt.List_mapT[any, string]("),
        ("Main_backwards", "rt.List_reverseT[any]("),
        ("Main_count", "rt.List_lengthT[any]("),
        // #229: the annotated polymorphic def is a Go generic now (doc 14
        // R12, lever §5.5), so the twin takes its own type parameter.
        ("Main_polyRev", "rt.List_reverseT[T1]("),
    ] {
        let body = func_body(&src, f);
        assert!(body.contains(twin), "{f} calls {twin}:\n{body}");
        for n in [
            "rt.AsListT[",
            "rt.AsInt(",
            "rt.Coerce[",
            "rt.List_mapAny(",
            "rt.List_reverseAny(",
        ] {
            assert!(!body.contains(n), "{f} has no {n}:\n{body}");
        }
    }
}

#[test]
fn a_list_read_from_an_open_record_keeps_the_erased_call() {
    let src = emit("anylist-control", PROGRAM);
    let body = func_body(&src, "Main_openItems");
    assert!(body.contains("rt.List_reverseAny("), "{body}");
    assert!(!body.contains("rt.List_reverseT["), "{body}");
}
