//! Regression: a too-deep NON-tail recursion is the classified
//! `RecursionLimit` error and the process lives (v0.32.6 P6b).
//!
//! Before the guard, `render (build 5000000 Leaf)` with `render` recursing in
//! a non-tail position (`"(" ++ render c ++ ")"`) grew the Go stack past its
//! 1 GB cap, and Go stopped the whole process with `fatal error: stack
//! overflow`: not a panic, so no handler saw it. A server lost every request
//! and every session, not only the one that recursed.
//!
//! The compiler now gives each recursive group a depth twin
//! (`rust/crates/lower/src/lower/rec_depth.rs`) and the runtime refuses a call
//! past the limit (`runtime-go/rt/rec_depth.go`). This test compiles and RUNS
//! a real Sky program:
//!
//!   * a 1,000,000-deep non-tail sum still answers;
//!   * a 5,000,000-deep non-tail render (top-level and `let`-bound) exits 1
//!     with the classified log line, not a fatal stack overflow;
//!   * in a server the deep request answers 500 and the next request is served;
//!   * `SKY_RECURSION_LIMIT` may only lower the limit.
//!
//! It also MEASURES the stack cost of one recursion level for several emitted
//! shapes (the depth at which each crashes under a 64 MiB stack cap) and fails
//! when one exceeds `recursionFrameBytes`, the number the default limit is
//! derived from. It needs a Go toolchain and curl, and fails, never skips,
//! without them (`live_gate`).

#![cfg(unix)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

#[path = "support/child_group.rs"]
mod child_group;
use child_group::ChildGroup;

const SKY: &str = env!("CARGO_BIN_EXE_sky");
const LIMIT: Duration = Duration::from_secs(420);

const SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Dict as Dict
import Sky.Core.Error exposing (Error)
import Sky.Core.List as List
import Sky.Core.String as String
import Sky.Core.System as System
import Sky.Core.Task as Task
import Sky.Http.Server as Server exposing (Request, Response)
import Std.Log exposing (println)


type Tree
    = Leaf
    | Node Tree


type alias Acc =
    { count : Int
    , label : String
    , total : Float
    , seen : List Int
    , last : Maybe String
    , index : Dict.Dict String Int
    }


build : Int -> Tree -> Tree
build n acc =
    if n <= 0 then
        acc

    else
        build (n - 1) (Node acc)


type alias Html =
    { tag : String
    , class : String
    , text : String
    , children : Int
    , depth : Int
    }


-- A view-shaped non-tail recursion: each level renders its child, then wraps
-- it in an element record (its own Go frame holds two of them).
render : Tree -> Html
render t =
    case t of
        Leaf ->
            { tag = "span", class = "leaf", text = ".", children = 0, depth = 0 }

        Node c ->
            let
                child =
                    render c
            in
            { tag = "div"
            , class = "node"
            , text = String.left 8 ("<" ++ child.tag ++ ">" ++ child.text)
            , children = child.children + 1
            , depth = child.depth + 1
            }


sumList : List Int -> Int
sumList xs =
    case xs of
        [] ->
            0

        x :: rest ->
            x + sumList rest


sumNum xs =
    case xs of
        [] ->
            0

        x :: rest ->
            x + sumNum rest


isEven : Int -> Bool
isEven n =
    if n == 0 then
        True

    else
        isOdd (n - 1)


isOdd : Int -> Bool
isOdd n =
    if n == 0 then
        False

    else
        isEven (n - 1)


countDown : Int -> Int
countDown n =
    let
        go k =
            if k <= 0 then
                0

            else
                1 + go (k - 1)
    in
    go n


heavy : Int -> Acc
heavy n =
    if n <= 0 then
        { count = 0, label = "", total = 0.0, seen = [], last = Nothing, index = Dict.empty }

    else
        let
            r =
                heavy (n - 1)

            key =
                "k" ++ String.fromInt (modBy 7 n)

            label =
                if modBy 2 n == 0 then
                    r.label

                else
                    key
        in
        { r
            | count = r.count + 1
            , label = label
            , total = r.total + toFloat n / 2.0
            , seen = List.take 3 (n :: r.seen)
            , last = Just key
            , index = Dict.insert key n r.index
        }


stepTask : Int -> Task Error Int
stepTask n =
    if n <= 0 then
        Task.succeed 0

    else
        stepTask (n - 1) |> Task.map (\x -> x + 1)


probeSum : Int -> Int
probeSum n =
    sumList (List.range 1 n)


probeNum : Int -> Int
probeNum n =
    sumNum (List.range 1 n)


probeRender : Int -> Int
probeRender n =
    (render (build n Leaf)).depth


probeEven : Int -> Bool
probeEven n =
    isEven n


probeLocal : Int -> Int
probeLocal n =
    countDown n


probeHeavy : Int -> Int
probeHeavy n =
    (heavy n).count


probeTask : Int -> Int
probeTask n =
    case Task.run (stepTask n) of
        Ok v ->
            v

        Err _ ->
            -1


deepRoute : Request -> Task Error Response
deepRoute _ =
    Task.succeed (Server.text ("DEEP=" ++ String.fromInt (probeRender 5000000)))


sumRoute : Request -> Task Error Response
sumRoute _ =
    Task.succeed (Server.text ("SUM=" ++ String.fromInt (probeSum 1000000)))


main : Task Error ()
main =
    case System.getenvOr "RD_MODE" "sum" of
        "server" ->
            System.getenvInt "RD_PORT"
                |> Task.andThen
                    (\port ->
                        Server.listen port
                            [ Server.get "/deep" deepRoute
                            , Server.get "/sum" sumRoute
                            ]
                    )

        "deep" ->
            println ("DEEP=" ++ String.fromInt (probeRender 5000000))

        "local" ->
            println ("LOCAL=" ++ String.fromInt (probeLocal 5000000))

        "probes" ->
            -- Keeps every probe the frame measurement calls in the program.
            println
                (String.join " "
                    [ String.fromInt (probeNum 10)
                    , if probeEven 10 then "even" else "odd"
                    , String.fromInt (probeHeavy 10)
                    , String.fromInt (probeTask 10)
                    ]
                )

        _ ->
            println ("SUM=" ++ String.fromInt (probeSum 1000000))
"#;

/// The Go test written into the built package: it measures the stack cost of
/// one level of each recursive shape as `cap / depth`, where `depth` is the
/// smallest depth that crashes under `debug.SetMaxStack(cap)` (a child process
/// per probe, since a stack overflow cannot be recovered).
const MEASURE_GO: &str = r#"package main

import (
	"fmt"
	"os"
	"os/exec"
	"runtime/debug"
	"sort"
	"strconv"
	"testing"
)

const measureCap = 64 << 20

var probes = map[string]func(int){
	"sumList":  func(n int) { Main_probeSum(n) },
	"sumNum":   func(n int) { Main_probeNum(n) },
	"render":   func(n int) { Main_probeRender(n) },
	"mutual":   func(n int) { Main_probeEven(n) },
	"localLet": func(n int) { Main_probeLocal(n) },
	"heavy":    func(n int) { Main_probeHeavy(n) },
	"taskMap":  func(n int) { Main_probeTask(n) },
}

func TestFrameChild(t *testing.T) {
	name := os.Getenv("FRAME_PROBE")
	if name == "" {
		t.Skip("child only")
	}
	n, _ := strconv.Atoi(os.Getenv("FRAME_DEPTH"))
	debug.SetMaxStack(measureCap)
	probes[name](n)
}

func survives(name string, n int) bool {
	cmd := exec.Command(os.Args[0], "-test.run=^TestFrameChild$")
	cmd.Env = append(os.Environ(), "FRAME_PROBE="+name, "FRAME_DEPTH="+strconv.Itoa(n))
	return cmd.Run() == nil
}

func TestFrameMeasure(t *testing.T) {
	names := make([]string, 0, len(probes))
	for n := range probes {
		names = append(names, n)
	}
	sort.Strings(names)
	for _, name := range names {
		lo, hi := 1, 1024
		for survives(name, hi) {
			lo = hi
			hi *= 2
			if hi > 1<<26 {
				t.Fatalf("%s never crashed under a %d-byte stack cap", name, measureCap)
			}
		}
		for hi-lo > 1 {
			mid := (lo + hi) / 2
			if survives(name, mid) {
				lo = mid
			} else {
				hi = mid
			}
		}
		fmt.Printf("FRAME %s %d %.1f\n", name, hi, float64(measureCap)/float64(hi))
	}
}
"#;

fn have_tool(name: &str, arg: &str) -> bool {
    Command::new(name)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn unique(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "sky-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn run_bounded(cmd: &mut Command, what: &str) -> Output {
    let out_path = unique("rd-out");
    let err_path = unique("rd-err");
    let mut child = ChildGroup::spawn(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(std::fs::File::create(&out_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&err_path).unwrap())),
    )
    .unwrap_or_else(|e| panic!("failed to run `{what}`: {e}"));
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        match child.child().try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                child.kill();
                panic!("`{what}` did not finish within {}s", LIMIT.as_secs());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let out = Output {
        status,
        stdout: std::fs::read(&out_path).unwrap_or_default(),
        stderr: std::fs::read(&err_path).unwrap_or_default(),
    };
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    out
}

fn both(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Build the fixture once for every test in this file.
fn built() -> &'static (PathBuf, PathBuf) {
    static BUILT: std::sync::OnceLock<(PathBuf, PathBuf)> = std::sync::OnceLock::new();
    BUILT.get_or_init(|| {
        let project = unique("recdepth");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(
            project.join("sky.toml"),
            "name = \"recdepth\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
        )
        .unwrap();
        std::fs::write(project.join("src/Main.sky"), SRC).unwrap();
        let out = run_bounded(
            Command::new(SKY)
                .args(["build", "src/Main.sky"])
                .current_dir(&project),
            "sky build src/Main.sky",
        );
        assert!(out.status.success(), "sky build failed:\n{}", both(&out));
        let bin = project.join("sky-out/app");
        (project, bin)
    })
}

fn prerequisites() -> bool {
    if !have_tool("go", "version") {
        required(Need::Go, false);
        return false;
    }
    true
}

fn run_mode(mode: &str, envs: &[(&str, &str)]) -> Output {
    let (project, bin) = built();
    let mut cmd = Command::new(bin);
    cmd.current_dir(project)
        .env_remove("SKY_RECURSION_LIMIT")
        .env("RD_MODE", mode);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    run_bounded(&mut cmd, &format!("app (RD_MODE={mode})"))
}

/// The run ended with the classified log line, not Go's fatal overflow.
fn assert_classified(o: &Output, what: &str) {
    let text = both(o);
    assert_eq!(
        o.status.code(),
        Some(1),
        "{what}: a too-deep recursion must exit 1 (classified), got {:?}:\n{}",
        o.status,
        tail(&text)
    );
    assert!(
        text.contains("RecursionLimit"),
        "{what}: no RecursionLimit class in the log:\n{}",
        tail(&text)
    );
    assert!(
        !text.contains("fatal error: stack overflow") && !text.contains("goroutine stack exceeds"),
        "{what}: the Go stack overflowed:\n{}",
        tail(&text)
    );
}

fn tail(s: &str) -> String {
    let n = s.len().saturating_sub(4000);
    let mut i = n;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    s[i..].to_string()
}

#[test]
fn a_million_deep_non_tail_sum_still_answers() {
    if !prerequisites() {
        return;
    }
    let o = run_mode("sum", &[]);
    assert!(
        o.status.success(),
        "1M-deep sum failed:\n{}",
        tail(&both(&o))
    );
    assert!(
        both(&o).contains("SUM=500000500000"),
        "wrong sum:\n{}",
        tail(&both(&o))
    );
}

#[test]
fn a_five_million_deep_non_tail_render_is_classified() {
    if !prerequisites() {
        return;
    }
    assert_classified(&run_mode("deep", &[]), "top-level render 5M");
    assert_classified(&run_mode("local", &[]), "let-bound recursion 5M");
}

#[test]
fn the_env_may_only_lower_the_limit() {
    if !prerequisites() {
        return;
    }
    // Lowered below 1M: the sum is refused.
    assert_classified(
        &run_mode("sum", &[("SKY_RECURSION_LIMIT", "1000")]),
        "SKY_RECURSION_LIMIT=1000",
    );
    // A raise is ignored (and said so): the deep render is still refused.
    let o = run_mode("deep", &[("SKY_RECURSION_LIMIT", "900000000")]);
    assert_classified(&o, "SKY_RECURSION_LIMIT=900000000");
    assert!(
        both(&o).contains("would raise the limit"),
        "the ignored raise is not reported:\n{}",
        tail(&both(&o))
    );
}

#[test]
fn a_server_answers_500_and_keeps_serving() {
    if !prerequisites() {
        return;
    }
    assert!(have_tool("curl", "--version"), "curl is required");
    let (project, bin) = built();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log_path = unique("rd-log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut cmd = Command::new(bin);
    cmd.current_dir(project)
        .env_remove("ENV")
        .env_remove("SKY_ENV")
        .env_remove("SKY_RECURSION_LIMIT")
        .env("RD_MODE", "server")
        .env("RD_PORT", port.to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut child = ChildGroup::spawn(&mut cmd).expect("spawn the server");
    let read_log = || {
        let mut buf = String::new();
        let _ = std::fs::File::open(&log_path).and_then(|mut f| f.read_to_string(&mut buf));
        buf
    };
    let mut get = |path: &str, child: &mut ChildGroup| -> (String, String) {
        let url = format!("http://127.0.0.1:{port}{path}");
        for _ in 0..480 {
            if let Ok(Some(status)) = child.child().try_wait() {
                panic!("the server died ({status}):\n{}", tail(&read_log()));
            }
            let out = Command::new("curl")
                .args(["-s", "--max-time", "120", "-w", "\n%{http_code}", &url])
                .output()
                .expect("run curl");
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if out.status.success() {
                let (body, code) = text.rsplit_once('\n').unwrap_or(("", ""));
                return (code.to_string(), body.to_string());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!("{url} never answered:\n{}", tail(&read_log()));
    };
    let (code, body) = get("/sum", &mut child);
    assert_eq!((code.as_str(), body.as_str()), ("200", "SUM=500000500000"));
    for round in 0..2 {
        let (code, _) = get("/deep", &mut child);
        assert_eq!(
            code, "500",
            "round {round}: the deep request must answer 500"
        );
        let (code, body) = get("/sum", &mut child);
        assert_eq!(
            (code.as_str(), body.as_str()),
            ("200", "SUM=500000500000"),
            "round {round}: the server must keep serving after the refusal"
        );
    }
    assert!(
        child.child().try_wait().unwrap().is_none(),
        "the server exited"
    );
    let log = read_log();
    child.kill();
    let _ = std::fs::remove_file(&log_path);
    assert!(
        log.contains("RecursionLimit"),
        "the refusal is not logged with its class:\n{}",
        tail(&log)
    );
    assert!(
        !log.contains("fatal error: stack overflow"),
        "the Go stack overflowed:\n{}",
        tail(&log)
    );
}

/// `recursionFrameBytes` in `runtime-go/rt/rec_depth.go`.
fn frame_bytes_constant() -> f64 {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../runtime-go/rt/rec_depth.go");
    let src = std::fs::read_to_string(&path).unwrap();
    let line = src
        .lines()
        .find(|l| l.trim_start().starts_with("recursionFrameBytes ="))
        .expect("recursionFrameBytes in rec_depth.go");
    line.split('=').nth(1).unwrap().trim().parse().unwrap()
}

#[test]
fn every_measured_recursion_frame_fits_the_limit() {
    if !prerequisites() {
        return;
    }
    let (project, _) = built();
    let dir = project.join("sky-out");
    std::fs::write(dir.join("zz_frame_measure_test.go"), MEASURE_GO).unwrap();
    let o = run_bounded(
        Command::new("go")
            .args(["test", "-count=1", "-v", "-run", "^TestFrameMeasure$", "."])
            .current_dir(&dir),
        "go test (frame measurement)",
    );
    let _ = std::fs::remove_file(dir.join("zz_frame_measure_test.go"));
    let text = both(&o);
    assert!(
        o.status.success(),
        "the frame measurement failed:\n{}",
        tail(&text)
    );
    let budget = frame_bytes_constant();
    let mut rows = Vec::new();
    for line in text.lines().filter(|l| l.starts_with("FRAME ")) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let bytes: f64 = parts[3].parse().unwrap();
        rows.push((parts[1].to_string(), parts[2].to_string(), bytes));
    }
    assert_eq!(rows.len(), 7, "seven shapes are measured:\n{}", tail(&text));
    eprintln!("bytes of Go stack per recursion level (64 MiB cap / crash depth):");
    for (name, depth, bytes) in &rows {
        eprintln!("  {name:<9} crash depth {depth:>8}  {bytes:>6.1} bytes/level");
    }
    for (name, _, bytes) in &rows {
        assert!(
            *bytes <= budget,
            "`{name}` uses {bytes} bytes of stack per level, more than recursionFrameBytes = \
             {budget} in runtime-go/rt/rec_depth.go: the default recursion limit no longer \
             keeps that shape under Go's stack cap. Measure again and raise the constant."
        );
    }
}
