//! v0.33.0: `[E3001]` from the driver shows the missing value (a witness of
//! Maranget usefulness, `ty::usefulness`) and names the file it is in, also
//! when that file is in a fetched `.skydeps` package. A dependency is
//! type-checked like the project's own code, so a nested hole there stops the
//! build, and the person needs the path to find it.
//!
//! Needs no Go toolchain: the exhaustiveness error stops the build before
//! emission.

use project::{build_example, BuildOptions};
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("sky-stdlib").is_dir() {
        assert!(dir.pop(), "no sky-stdlib ancestor");
    }
    dir
}

#[test]
fn a_nested_hole_in_a_skydeps_module_names_the_witness_and_the_file() {
    let repo = repo_root();
    let dir = std::env::temp_dir().join(format!(
        "sky-exhaustive-witness-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let src = dir.join("src");
    let slug = "github.com_test_holedep";
    let dep_src = dir.join(".skydeps").join(slug).join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dep_src).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"exhaustive-witness\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n\
         [dependencies]\n\"github.com/test/holedep\" = \"v0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dep_src.join("HoleDep.sky"),
        "module HoleDep exposing (describe)\n\nimport Sky.Core.Prelude exposing (..)\n\n\n\
         describe : Result String (Maybe Int) -> String\ndescribe r =\n    case r of\n        \
         Ok (Just v) ->\n            String.fromInt v\n\n        Err e ->\n            e\n",
    )
    .unwrap();
    std::fs::write(
        src.join("Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\n\
         import Std.Log exposing (println)\nimport HoleDep\n\n\n\
         main =\n    println (HoleDep.describe (Ok Nothing))\n",
    )
    .unwrap();

    let out = dir.join("sky-out-test");
    let report = build_example(&BuildOptions {
        repo_root: repo.clone(),
        example_dir: dir.clone(),
        out_dir_name: "sky-out-test".to_string(),
        out_dir_abs: Some(out.clone()),
        run: false,
        stdin: None,
        entry_module: None,
        progress: false,
        embed_bundle: None,
        wasm: false,
    });
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        !report.emitted,
        "a non-exhaustive dependency must stop the build"
    );
    assert!(
        report.note.contains("[E3001]") && report.note.contains("missing: Ok Nothing"),
        "the witness `Ok Nothing` must be shown: {}",
        report.note
    );
    assert!(
        report
            .note
            .contains(&format!(".skydeps/{slug}/src/HoleDep.sky:")),
        "the `.skydeps` file must be named: {}",
        report.note
    );
}
