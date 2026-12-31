//! A closure that reads only fields of a captured record must not keep the
//! whole record alive (`rust/crates/lower/src/capture.rs`, #547 round 2).
//!
//! `Std.Codec.field`'s encoder closure named the previous builder, so every
//! intermediate builder of a long `|> Codec.field` chain stayed alive: 32 MB of
//! live heap for one 400-field codec, and a large web:app client's wasm memory
//! grew by 45 MB at sign-in. The same shape in user code (a builder record
//! whose closure reads `b.enc` while `b.items` grows) kept 34 MB alive for a
//! chain of 2,000 steps.
//!
//! This test builds a program with both, adds a Go test file to the emitted
//! package that measures the live heap (after `runtime.GC`) each one keeps,
//! and requires each under 4 MB. Measured on this change: 0.23 MB and 0.17 MB;
//! on Sky 0.35.4: 32 MB and 34 MB.

use std::path::PathBuf;
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");
const FIELDS: usize = 400;
const STEPS: usize = 2000;
const LIMIT: i64 = 4 * 1024 * 1024;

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
        "sky-capture-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

fn program() -> String {
    let mut s = String::from(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.List as List\n\
         import Sky.Core.String as String\n\
         import Std.Codec as Codec exposing (Codec)\n\
         import Std.Log exposing (println)\n\n\n",
    );
    let fields: Vec<String> = (0..FIELDS).map(|k| format!("f{k} : Int")).collect();
    s += &format!(
        "type alias Big =\n    {{ {}\n    }}\n\n\n",
        fields.join("\n    , ")
    );
    s += "bigCodec : Codec Big\nbigCodec =\n    Codec.object Big\n";
    for k in 0..FIELDS {
        s += &format!("        |> Codec.field \"f{k}\" .f{k} Codec.int\n");
    }
    s += "        |> Codec.buildObject\n\n\n";
    let values: Vec<String> = (0..FIELDS).map(|k| format!("f{k} = {k}")).collect();
    s += &format!(
        "big : Big\nbig =\n    {{ {}\n    }}\n\n\n",
        values.join("\n    , ")
    );
    s += "type alias Builder =\n    { enc : Int -> Int\n    , items : List Int\n    }\n\n\n";
    s += "step : Builder -> Int -> Builder\nstep b k =\n    { enc = \\x -> b.enc x + k\n    , items = b.items ++ [ k ]\n    }\n\n\n";
    s += "chain : Int -> Builder\nchain n =\n    List.foldl (\\k b -> step b k) { enc = \\x -> x, items = [] } (List.range 1 n)\n\n\n";
    s += &format!(
        "main =\n    println (String.fromInt ((chain {STEPS}).enc 1) ++ \" \" ++ String.fromInt (String.length (Codec.toJson bigCodec big)))\n"
    );
    s
}

const MEASURE: &str = r#"package main

import (
	"fmt"
	"runtime"
	"testing"
)

func liveHeap() uint64 {
	runtime.GC()
	runtime.GC()
	var m runtime.MemStats
	runtime.ReadMemStats(&m)
	return m.HeapAlloc
}

func TestSkyRetainedHeap(t *testing.T) {
	base := liveHeap()
	c := Main_bigCodec()
	afterCodec := liveHeap()
	b := Main_chain(STEPS)
	afterChain := liveHeap()
	runtime.KeepAlive(c)
	runtime.KeepAlive(b)
	fmt.Printf("SKY_RETAINED %d %d\n", int64(afterCodec)-int64(base), int64(afterChain)-int64(afterCodec))
}
"#;

#[cfg(unix)]
#[test]
fn a_closure_over_a_record_keeps_only_the_fields_it_reads() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = scratch();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"capture\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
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
    // Each `.field` getter is the shared `rt.FieldGetter`, not one generated Go
    // function per accessor (2,198 of them in a large web:app client).
    let go = std::fs::read_to_string(dir.join("sky-out/main.go")).unwrap();
    assert!(
        go.contains("rt.FieldGetter(\"F399\")") && !go.contains("func(_r any) any"),
        "an accessor passed as a function must be rt.FieldGetter"
    );
    let run = Command::new(dir.join("sky-out/app"))
        .current_dir(&dir)
        .output()
        .expect("run the app");
    // (chain 2000).enc 1 = 1 + (1 + … + 2000) = 2001001.
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.trim_start().starts_with("2001001 "),
        "stdout {stdout:?}, stderr {}",
        String::from_utf8_lossy(&run.stderr)
    );
    std::fs::write(
        dir.join("sky-out/zz_retained_test.go"),
        MEASURE.replace("STEPS", &STEPS.to_string()),
    )
    .unwrap();
    let test = Command::new("go")
        .args([
            "test",
            "-v",
            "-count=1",
            "-run",
            "TestSkyRetainedHeap",
            "-timeout",
            "300s",
            ".",
        ])
        .current_dir(dir.join("sky-out"))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn go test");
    let text = String::from_utf8_lossy(&test.stdout).to_string();
    assert!(
        test.status.success(),
        "go test failed:\n{text}\n{}",
        String::from_utf8_lossy(&test.stderr)
    );
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("SKY_RETAINED "))
        .unwrap_or_else(|| panic!("no measurement in:\n{text}"));
    let nums: Vec<i64> = line
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert!(
        nums[0] < LIMIT,
        "a {FIELDS}-field Codec keeps {} bytes alive (limit {LIMIT}): its builders are retained",
        nums[0]
    );
    assert!(
        nums[1] < LIMIT,
        "a {STEPS}-step builder chain keeps {} bytes alive (limit {LIMIT}): a closure keeps its whole record",
        nums[1]
    );
    let _ = std::fs::remove_dir_all(&dir);
}
