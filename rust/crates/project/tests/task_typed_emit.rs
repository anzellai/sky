//! #230: `Task.map` and `Task.sequence` go to their typed runtime twins
//! (`rt.Task_mapT`, `rt.Task_sequenceT`), so the call site narrows nothing.
//!
//! Doc 14 origin R5 (the kernel return, `lower.rs::kernel_call_lowered`) and,
//! for the callback, R1/R2 (a typed lambda in the erased `any` slot narrows
//! its argument with `rt.AsInt`). Lever §5.3, a typed kernel entry point
//! (`task_map_plan`, `task_sequence_plan`). `runtime-go/rt/task_twins_test.go`
//! checks each twin against its erased kernel. The negative controls: a
//! callback that returns a function (`adders`) and a kernel callback
//! (`labels`, `Task.map String.fromInt`, which in the erased slot narrows
//! nothing and in a typed slot would gain an `rt.AsString` eta wrapper) keep
//! the erased call.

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
        "sky-task-emit-{tag}-{}-{}",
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
        "name = \"task-emit\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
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
    let head = format!("func {name}(");
    let start = src
        .find(&head)
        .unwrap_or_else(|| panic!("{name} is emitted:\n{src}"));
    let rest = &src[start..];
    let end = rest[1..]
        .find("\nfunc ")
        .or_else(|| rest[1..].find("\nvar "))
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    &rest[..end]
}

const TASKS: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Std.Log exposing (println)


doubled : Task Error Int -> Task Error Int
doubled t =
    Task.map (\n -> n * 2) t


labels : Task Error Int -> Task Error String
labels t =
    t |> Task.map String.fromInt


everything : List (Task Error Int) -> Task Error (List Int)
everything ts =
    Task.sequence ts


adders : Task Error Int -> Task Error (Int -> Int)
adders t =
    Task.map (\n -> \m -> n + m) t


main =
    Task.run
        (everything [ doubled (Task.succeed 2), Task.succeed 3 ]
            |> Task.andThen (\xs -> labels (Task.succeed (List.length xs)))
            |> Task.andThen (\s -> adders (Task.succeed 1) |> Task.andThen (\f -> println (s ++ String.fromInt (f 4))))
        )
"#;

/// The tracked narrowings (`xtask coerce-floor`'s TRACKED set) a typed call
/// site must not contain.
const NARROWINGS: &[&str] = &["rt.Coerce[", "rt.AsInt(", "rt.AsString(", "rt.AsListT["];

#[test]
fn task_map_and_sequence_use_their_typed_twins_and_narrow_nothing() {
    let src = emit("tasks", TASKS);
    for (f, twin) in [
        (
            "Main_doubled",
            "rt.Task_mapT[Sky_Core_Error_Error, int, int](",
        ),
        (
            "Main_everything",
            "rt.Task_sequenceT[Sky_Core_Error_Error, int](",
        ),
    ] {
        let body = func_body(&src, f);
        assert!(body.contains(twin), "{f} calls {twin}:\n{body}");
        assert!(
            !body.contains("rt.Task_map(") && !body.contains("rt.Task_sequence("),
            "{f} keeps no erased call:\n{body}"
        );
        for n in NARROWINGS {
            assert!(!body.contains(n), "{f} narrows nothing ({n}):\n{body}");
        }
    }
}

#[test]
fn a_func_payload_or_a_kernel_callback_keeps_the_erased_call() {
    let src = emit("tasks-control", TASKS);
    for f in ["Main_adders", "Main_labels"] {
        let body = func_body(&src, f);
        assert!(body.contains("rt.Task_map("), "{body}");
        assert!(!body.contains("rt.Task_mapT["), "{body}");
    }
    let labels = func_body(&src, "Main_labels");
    assert!(!labels.contains("rt.AsString("), "{labels}");
}
