//! The outlining pass (`rust/crates/lower/src/shape.rs`, issue #547) must emit
//! Go that builds and means what the source means, on every shape it rewrites.
//!
//! A large Go function's stack-map table grows with the square of its size,
//! and a wasm module keeps it in linear memory: a large web:app client started
//! at 350 MB. The pass bounds each function (`rt.Outline`, `rt.OutlineStep`
//! chunks). This test builds one program with each shape the pass touches, at
//! a size over its budget, runs it, and checks the printed value:
//!
//!   * a nested `case` of 1,000 arms inside one arm of an outer `case`, with a
//!     TCO jump in the outer one (the usual `update (PageMsg sub) m`);
//!   * an `else if` chain of 240 arms;
//!   * a generic function whose arms return a type parameter (`rt.Step[T]`);
//!   * a function returning `()` (`struct{}`);
//!   * a large `case` in a non-tail position (an IIFE of its own type);
//!   * a self-recursive `case` of 600 arms that jump (TCO) from inside chunks.

use std::path::PathBuf;
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-outline-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

const INNER: usize = 1000;
// Under the parser's nesting limit (256 levels of `else if`).
const CHAIN: usize = 240;
const ARMS: usize = 600;

fn program() -> String {
    let mut s = String::from(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.String as String\n\
         import Std.Log exposing (println)\n\n",
    );
    let inner: Vec<String> = (0..INNER).map(|k| format!("I{k} Int")).collect();
    s += &format!("type Inner\n    = {}\n\n", inner.join("\n    | "));
    s += "type Outer\n    = Page Inner\n    | Other Int\n\n";
    s += "stepOuter : Outer -> Int -> Int\nstepOuter msg acc =\n    case msg of\n";
    s += "        Other n ->\n            if n > 0 then\n                stepOuter (Page (I3 n)) acc\n\n            else\n                acc\n\n";
    s += "        Page sub ->\n            case sub of\n";
    for k in 0..INNER {
        s += &format!("                I{k} n ->\n                    acc + n * {k}\n\n");
    }
    s += "pick : String -> Int\npick s =\n";
    for i in 0..CHAIN {
        let kw = if i == 0 { "if" } else { "else if" };
        s += &format!(
            "    {kw} s == \"a{i}\" then\n        String.length s * {i} - String.length s * {i} + {i}\n\n"
        );
    }
    s += "    else\n        -1\n\n";
    s += "choose : Int -> a -> a -> a\nchoose n x y =\n    case n of\n";
    for i in 0..ARMS {
        let v = if i % 2 == 0 { "x" } else { "y" };
        s += &format!("        {i} ->\n            {v}\n\n");
    }
    s += "        _ ->\n            x\n\n";
    s += "check : Int -> ()\ncheck n =\n    case n of\n";
    for i in 0..ARMS {
        s += &format!("        {i} ->\n            ()\n\n");
    }
    s += "        _ ->\n            ()\n\n";
    s += "total : Int -> Int\ntotal n =\n    let\n        v =\n            case n of\n";
    for i in 0..ARMS {
        s += &format!("                {i} ->\n                    {}\n\n", i * 2);
    }
    s += "                _ ->\n                    0\n    in\n    1 + v\n\n";
    // A self-recursive case whose arms jump (TCO) from inside chunks.
    s += "walk : Int -> Int -> Int\nwalk n acc =\n    case n of\n        0 ->\n            acc\n\n";
    for k in 1..ARMS {
        s += &format!("        {k} ->\n            walk {} (acc + {k})\n\n", k - 1);
    }
    s += "        _ ->\n            walk 0 (acc + 1)\n\n";
    s += "main =\n    case check 5 of\n        () ->\n            println (String.fromInt (stepOuter (Page (I7 5)) 1 + stepOuter (Other 4) 2 + pick \"a201\" + choose 41 10 20 + total 77 + walk 599 0 + walk 1000 0))\n";
    s
}

#[cfg(unix)]
#[test]
fn every_outlined_shape_builds_and_computes_the_source_value() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = scratch();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"outline\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), program()).unwrap();
    let out = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky build");
    assert!(
        out.status.success(),
        "sky build failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let go = std::fs::read_to_string(dir.join("sky-out/main.go")).unwrap();
    assert!(go.contains("rt.OutlineStep("), "no chunk was emitted");
    assert!(go.contains("rt.Outline("), "no branch was outlined");
    assert!(go.contains("rt.StepJump["), "no TCO jump left a chunk");
    let run = Command::new(dir.join("sky-out/app"))
        .current_dir(&dir)
        .output()
        .expect("run the app");
    // stepOuter (Page (I7 5)) 1 = 36; stepOuter (Other 4) 2 = 2 + 12 = 14;
    // pick "a201" = 201; choose 41 10 20 = 20; total 77 = 1 + 154 = 155;
    // walk 599 0 = 1 + … + 599 = 179700; walk 1000 0 = 1.
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.trim_end().ends_with("180127"),
        "stdout {stdout:?}, stderr {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
