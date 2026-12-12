//! v0.33.0 P1b: `sky audit`, and its step in `sky verify` and check in
//! `sky doctor`.
//!
//! * `--offline` checks nothing, says "not checked" for each module and exits
//!   non-zero; an app with no build output is not checked either. A gate that
//!   could not check has not passed.
//! * `sky verify --offline` fails at the audit step; `--skip-audit` leaves the
//!   step out and says so.
//! * The falsifier: `tests/security-fixtures/vulnerable-app` pins
//!   github.com/golang-jwt/jwt/v4 v4.5.1 with `sky add` and calls the
//!   vulnerable parser (GO-2025-3553). `sky audit` must fail on it, naming the
//!   advisory and the `sky add` that fixes it, and `sky doctor` must then
//!   report the failed audit. This leg fetches the pinned scanners and the
//!   vulnerability databases, so it needs a Go toolchain and the network
//!   (`Need::Network`, listed in NETWORK_SITES: an advisory database that is
//!   down is not a defect in this repository).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sky-p1b-audit-{tag}-{}", std::process::id()));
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
        "name = \"audithello\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Std.Log exposing (println)\n\n\nmain =\n    println \"hi\"\n",
    )
    .unwrap();
}

#[test]
fn offline_and_unbuilt_apps_are_not_checked_and_fail() {
    let d = scratch("offline");
    hello(&d);
    // No build output: nothing to check is not a pass.
    let o = sky(&d, &["audit", "--no-build"]);
    let t = text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(t.contains("no generated Go module was found"), "{t}");
    assert!(t.contains("NOT CHECKED"), "{t}");

    // A generated module, --offline: reported as not checked, exit 1.
    std::fs::create_dir_all(d.join("sky-out")).unwrap();
    std::fs::write(d.join("sky-out/go.mod"), "module sky-app\n\ngo 1.26.0\n").unwrap();
    let o = sky(&d, &["audit", "--offline"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(
        t.contains("sky-out: not checked (--offline): govulncheck and osv-scanner did not run"),
        "{t}"
    );
    assert!(!t.contains("audit passed"), "{t}");
    // The record says so, and the doctor reports it.
    let rec = std::fs::read_to_string(d.join("sky-out/sky-audit.json")).unwrap();
    assert!(rec.contains("\"passed\": false"), "{rec}");
    let o = sky(&d, &["doctor"]);
    let t = text(&o);
    assert!(
        t.contains("the last `sky audit` of this build did not pass"),
        "{t}"
    );

    // An unknown flag is a usage error, not a silent audit.
    let o = sky(&d, &["audit", "--ofline"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}

/// `--ignore <ID>=<YYYY-MM-DD>:<reason>`: an ignore with no date or no reason
/// is a usage error, and an ignore past its date fails the audit naming it,
/// even when nothing could be checked to match it. `sky verify` takes the
/// same flag and refuses the same malformed values.
#[test]
fn an_ignore_needs_a_date_and_a_reason_and_an_expired_one_fails() {
    let d = scratch("ignore");
    hello(&d);
    std::fs::create_dir_all(d.join("sky-out")).unwrap();
    std::fs::write(d.join("sky-out/go.mod"), "module sky-app\n\ngo 1.26.0\n").unwrap();
    for bad in [
        "GO-2025-3553",
        "GO-2025-3553=2027-01-31",
        "GO-2025-3553=2027-02-30:x",
    ] {
        let o = sky(&d, &["audit", "--offline", "--ignore", bad]);
        assert_eq!(o.status.code(), Some(2), "{bad}: {}", text(&o));
        let o = sky(&d, &["verify", "--offline", &format!("--ignore={bad}")]);
        assert_eq!(o.status.code(), Some(2), "verify {bad}: {}", text(&o));
    }
    let o = sky(
        &d,
        &[
            "audit",
            "--offline",
            "--ignore",
            "GO-2025-3553=2020-01-31:waiting for the upstream fix",
        ],
    );
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(
        t.contains("the ignore of GO-2025-3553 expired on 2020-01-31 (reason given: waiting for the upstream fix)"),
        "{t}"
    );
    let rec = std::fs::read_to_string(d.join("sky-out/sky-audit.json")).unwrap();
    assert!(rec.contains("expired on 2020-01-31"), "{rec}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn verify_runs_the_audit_step() {
    if !required(Need::Go, go_on_path()) {
        return;
    }
    let d = scratch("verify");
    hello(&d);
    let o = sky(&d, &["verify", "--offline"]);
    let t = text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(t.contains("✓ check"), "{t}");
    assert!(t.contains("✗ audit    NOT CHECKED"), "{t}");
    assert!(t.contains("verify failed: audit"), "{t}");

    let o = sky(&d, &["verify", "--skip-audit"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("– audit    NOT CHECKED (--skip-audit)"), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn init_production_names_the_audit() {
    let d = scratch("init");
    let o = sky(&d, &["init", "prodapp", "--production"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("sky audit"), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        let name = e.file_name();
        if name == "sky-out" || name == "sky-ffi" || name == ".skycache" {
            continue;
        }
        if p.is_dir() {
            copy_dir(&p, &to.join(&name));
        } else {
            std::fs::copy(&p, to.join(&name)).unwrap();
        }
    }
}

/// The falsifier: a `sky add` pin with a known, called vulnerability fails the
/// audit. Red before `sky audit` existed (unknown command), and red if either
/// scanner's findings stop failing the verdict.
#[test]
fn the_vulnerable_fixture_app_fails_the_audit() {
    if !required(Need::Go, go_on_path()) {
        return;
    }
    let probe = Command::new("go")
        .args(["mod", "download", "github.com/golang-jwt/jwt/v4@v4.5.1"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !required(Need::Network, probe) {
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/security-fixtures/vulnerable-app");
    let d = scratch("fixture");
    copy_dir(&fixture, &d);
    let o = sky(&d, &["install"]);
    assert!(o.status.success(), "sky install:\n{}", text(&o));
    let o = sky(&d, &["audit"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("✗ audit failed"), "{t}");
    // govulncheck: the app calls the vulnerable parser.
    assert!(
        t.contains(
            "github.com/golang-jwt/jwt/v4 v4.5.1 GO-2025-3553 is called (Parser.ParseUnverified)"
        ),
        "{t}"
    );
    // OSV: the module version is vulnerable.
    assert!(
        t.contains("github.com/golang-jwt/jwt/v4 v4.5.1 has GO-2025-3553"),
        "{t}"
    );
    assert!(
        t.contains("`sky add github.com/golang-jwt/jwt/v4@v4.5.2`"),
        "the fix is named:\n{t}"
    );
    let o = sky(&d, &["doctor"]);
    let t = text(&o);
    assert!(
        t.contains("the last `sky audit` of this build did not pass"),
        "{t}"
    );
    assert!(t.contains("GO-2025-3553"), "{t}");

    // A live ignore sets both findings (govulncheck's and OSV's) aside and
    // says until when and why; nothing about the advisory is VULNERABLE.
    let o = sky(
        &d,
        &[
            "audit",
            "--no-build",
            "--ignore",
            "GO-2025-3553=2099-12-31:the fixture pins it on purpose",
            "--vex",
            "fixture.vex.json",
        ],
    );
    let t = text(&o);
    // #400, the real-world falsifier: the app CALLS the vulnerable parser, so
    // its VEX statement is `affected`, never `not_affected`, and the ignore's
    // reason is in the statement without changing that.
    let vex: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(d.join("fixture.vex.json")).unwrap())
            .unwrap();
    let st = vex["statements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["vulnerability"]["name"] == "GO-2025-3553")
        .unwrap_or_else(|| panic!("no statement for GO-2025-3553: {vex}"));
    assert_eq!(st["status"], "affected", "{st}");
    assert!(st.get("justification").is_none(), "{st}");
    assert!(
        st["action_statement"]
            .as_str()
            .unwrap_or_default()
            .contains("the fixture pins it on purpose"),
        "{st}"
    );
    assert!(
        t.contains("ignored until 2099-12-31: the fixture pins it on purpose: "),
        "{t}"
    );
    assert!(
        !t.lines()
            .any(|l| l.contains("VULNERABLE") && l.contains("GO-2025-3553")),
        "{t}"
    );
    // Past its date the ignore no longer applies: the finding is back, and
    // the expired ignore is named.
    let o = sky(
        &d,
        &[
            "audit",
            "--no-build",
            "--ignore=GO-2025-3553=2020-01-01:the fixture pins it on purpose",
        ],
    );
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("GO-2025-3553 is called"), "{t}");
    assert!(
        t.contains("the ignore of GO-2025-3553 expired on 2020-01-01"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(&d);
}
