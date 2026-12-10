//! Regression (v0.33.3): a Sky.Live session whose model holds a stdlib ADT
//! with a typed container payload could not be saved by a DB session store.
//!
//! A stdlib ADT is the `rt.SkyADT` carrier: its payload sits in `Fields []any`,
//! so `Std.I18n.Text`'s `List ( String, String, String )` is an unnamed
//! `[]rt.T3[string, string, string]` behind an interface. gob refused it
//! (`type not registered for interface`), and gob's registry is per process,
//! so a restarted process must register the type at boot to read a stored
//! session back. The codegen boot list `rt.RegisterSkyGobTypes` now names the
//! Go type of every `rt.SkyADT` payload field the program has.
//!
//! This test pins those boot entries for a real program that uses
//! `Std.I18n.Text`, `Std.I18n.Overrides` and `Std.Money.Rates`, and runs it.
//! The runtime half (encode and a fresh-process decode) is
//! `runtime-go/rt/live_store_adt_container_gob_test.go`.
//!
//! Needs a Go toolchain (`sky build` runs `go build`) and fails, never skips,
//! without one.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

const SRC: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Maybe as Maybe
import Std.Decimal as Decimal
import Std.I18n as I18n exposing (Overrides, Text)
import Std.Log exposing (println)
import Std.Money as Money exposing (Currency(..), Rates)


type alias Model =
    { notice : Text, overrides : Overrides, rates : Rates }


model : Model
model =
    { notice = I18n.text "shop.added" [ ( "item", I18n.string "Tea" ) ]
    , overrides = I18n.noOverrides
    , rates = Money.rates [ ( GBP, EUR, Decimal.fromInt 2 ) ]
    }


main =
    println (Maybe.withDefault "none" (I18n.textKey model.notice))
"#;

fn scratch() -> PathBuf {
    let uniq = format!(
        "sky-adtpayloadgob-{}-{}",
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
        "name = \"adtpayloadgob\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), SRC).unwrap();
    dir
}

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn build(dir: &Path) -> String {
    let out = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn sky build");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    s
}

#[test]
fn boot_gob_list_names_stdlib_adt_container_payloads() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let dir = scratch();
    let log = build(&dir);
    let bin = dir.join("sky-out").join("app");
    assert!(bin.is_file(), "the program must build (log:\n{log})");
    let go = std::fs::read_to_string(dir.join("sky-out").join("main.go")).unwrap();
    let line = go
        .lines()
        .find(|l| l.contains("rt.RegisterSkyGobTypes("))
        .unwrap_or_else(|| panic!("no boot gob registration in main.go:\n{go}"));
    // Std.I18n.Text and Std.I18n.Overrides: List ( String, String, String ).
    assert!(
        line.contains("(*[]rt.T3[string, string, string])(nil)"),
        "the Text / Overrides payload must be registered at boot:\n{line}"
    );
    // Std.Money.Rates: List ( String, String, Decimal ). Decimal is a
    // `rt.SkyADT` alias.
    assert!(
        line.contains("(*[]rt.T3[string, string, Std_Decimal_Decimal])(nil)"),
        "the Rates payload must be registered at boot:\n{line}"
    );
    let out = Command::new(&bin)
        .current_dir(&dir)
        .output()
        .expect("run app");
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "output:\n{combined}");
    assert!(combined.contains("shop.added"), "output:\n{combined}");
    let _ = std::fs::remove_dir_all(&dir);
}
