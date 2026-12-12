//! #400: `sky audit --vex <file>` and `sky audit --licences`.
//!
//! * `--vex` writes a statement for each `--ignore`, with its date and reason.
//!   When the audit could not check (`--offline`), an ignore that matches no
//!   finding is `under_investigation`, never `fixed`. The status rules and
//!   the schema validation of both formats are unit tests (src/vex.rs).
//! * `--licences` on a real build passes under the default policy, names the
//!   licences, and fails (exit 1) on a policy that denies one of them or does
//!   not allow it. A policy file it cannot read is a usage error (exit 2).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sky-400-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sky(dir: &Path, args: &[&str]) -> Output {
    Command::new(SKY)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("run sky")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn go_on_path() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn hello(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"vexhello\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Std.Log exposing (println)\n\n\nmain =\n    println \"hi\"\n",
    )
    .unwrap();
}

#[test]
fn vex_states_each_ignore_and_never_claims_fixed_without_checking() {
    let d = scratch("vex");
    hello(&d);
    std::fs::create_dir_all(d.join("sky-out")).unwrap();
    std::fs::write(d.join("sky-out/go.mod"), "module sky-app\n\ngo 1.26.0\n").unwrap();
    for (format, file) in [("openvex", "v.json"), ("cyclonedx", "v.cdx.json")] {
        let o = sky(
            &d,
            &[
                "audit",
                "--offline",
                "--vex",
                file,
                "--format",
                format,
                "--ignore",
                "GO-2099-0001=2099-01-31:the parser is not reachable",
            ],
        );
        let t = text(&o);
        assert_eq!(o.status.code(), Some(1), "not checked is not a pass: {t}");
        let v = std::fs::read_to_string(d.join(file)).unwrap_or_default();
        assert!(v.contains("GO-2099-0001"), "{v}");
        assert!(v.contains("the parser is not reachable"), "{v}");
        assert!(v.contains("2099-01-31"), "{v}");
        if format == "openvex" {
            assert!(v.contains("\"status\": \"under_investigation\""), "{v}");
            assert!(v.contains("https://openvex.dev/ns/v0.2.0"), "{v}");
        } else {
            assert!(v.contains("\"state\": \"in_triage\""), "{v}");
        }
        assert!(!v.contains("\"fixed\"") && !v.contains("resolved"), "{v}");
    }
    let o = sky(
        &d,
        &["audit", "--offline", "--vex", "v.json", "--format", "spdx"],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn licences_follow_the_policy() {
    if !required(Need::Go, go_on_path()) {
        return;
    }
    let d = scratch("licences");
    hello(&d);
    let o = sky(&d, &["build"]);
    assert!(o.status.success(), "sky build: {}", text(&o));

    // The default policy: the runtime's modules are permissive or MPL-2.0.
    let o = sky(&d, &["audit", "--licences", "--no-build"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("every licence allowed by the policy"), "{t}");
    assert!(t.contains("BSD-3-Clause"), "{t}");

    // A deny list that names one of them refuses it, exit 1.
    std::fs::write(
        d.join("deny.toml"),
        "[licences]\ndeny = [\"BSD-3-Clause\"]\n",
    )
    .unwrap();
    let o = sky(
        &d,
        &["audit", "--licences", "--no-build", "--policy", "deny.toml"],
    );
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(
        t.contains("REFUSED") && t.contains("BSD-3-Clause is on the deny list"),
        "{t}"
    );

    // An allow list without it refuses it too: not on the allow list.
    std::fs::write(d.join("narrow.toml"), "[licences]\nallow = [\"MIT\"]\n").unwrap();
    let o = sky(
        &d,
        &[
            "audit",
            "--licences",
            "--no-build",
            "--policy",
            "narrow.toml",
        ],
    );
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("is not on the allow list"), "{t}");

    // A policy it cannot read is a usage error.
    std::fs::write(d.join("bad.toml"), "[licences]\nallow = MIT\n").unwrap();
    let o = sky(
        &d,
        &["audit", "--licences", "--no-build", "--policy", "bad.toml"],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    std::fs::write(d.join("typo.toml"), "[licences]\nalow = [\"MIT\"]\n").unwrap();
    let o = sky(
        &d,
        &["audit", "--licences", "--no-build", "--policy", "typo.toml"],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}
