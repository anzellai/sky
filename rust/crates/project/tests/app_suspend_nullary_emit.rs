//! `App.suspend : Cmd msg` is a zero-argument kernel (`func Tui_suspend()`).
//! In every value slot (a direct return, a CAF, a batch, a tuple from
//! `update`) it must be CALLED: a bare `rt.Tui_suspend` is a Go func in the
//! erased Cmd slot, and the terminal loop never sees the command (the
//! program did not stop on Ctrl-Z).
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf()
}

#[test]
fn app_suspend_is_invoked_in_every_value_slot() {
    let dir = std::env::temp_dir().join(format!(
        "sky-app-suspend-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("sky.toml"), "[project]\nname=\"app-suspend\"\n").unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        r#"module Main exposing (main)
import Sky.Core.Prelude exposing (..)
import Sky.Core.List as List
import Std.App as App
import Std.Log exposing (println)

direct : () -> Cmd msg
direct _ =
    App.suspend

cached : Cmd msg
cached =
    App.suspend

batched : () -> Cmd msg
batched _ =
    Cmd.batch [ Cmd.none, App.suspend ]

step : Int -> ( Int, Cmd msg )
step n =
    ( n, App.suspend )

main : Task Error ()
main =
    println (String.fromInt (List.length [ direct (), cached, batched (), Tuple.second (step 1) ]))
"#,
    )
    .unwrap();
    let emitted = project::emit_example_source(&repo_root(), &dir);
    let _ = std::fs::remove_dir_all(&dir);
    let go = emitted.unwrap_or_else(|error| panic!("valid App.suspend fixture failed: {error}"));
    assert!(
        go.contains("rt.Tui_suspend()"),
        "App.suspend must be emitted:\n{go}"
    );
    for (at, _) in go.match_indices("rt.Tui_suspend") {
        assert!(
            go[at + "rt.Tui_suspend".len()..].starts_with("()"),
            "a bare zero-argument App.suspend kernel escaped into an erased Cmd slot"
        );
    }
}
