//! #401: `sky audit --posture` (the gate) and `sky doc --evidence posture`
//! (the report) on scaffolded projects.
//!
//! * A `sky init --production` project (and a plain `sky init` one) passes
//!   `sky audit --posture --check` with no finding.
//! * A builder that weakens a default makes the gate exit 1, naming the
//!   finding and its fix; the report command still exits 0.
//! * A policy file that requires a stricter state makes the gate fail.
//! * No output contains a value of the environment file: values are planted
//!   and searched for in the gate's output and in both report formats.
//!
//! * The builders are read from the type-checked program: a builder in a def
//!   that `main` does not reach, in a comment or in a string sets nothing,
//!   and a builder applied through a helper (its argument passed in as a
//!   parameter, or named by a top-level value) counts.
//!
//! Each control's flip is a unit test in src/posture.rs.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sky-401-{tag}-{}", std::process::id()));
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

#[test]
fn scaffolded_projects_pass_the_posture_gate() {
    let d = scratch("init");
    for (name, extra) in [("prodapp", &["--production"][..]), ("devapp", &[][..])] {
        let mut args = vec!["init", name];
        args.extend_from_slice(extra);
        let o = sky(&d, &args);
        assert!(o.status.success(), "sky init: {}", text(&o));
        let p = d.join(name);
        let o = sky(&p, &["audit", "--posture", "--check"]);
        let t = text(&o);
        assert!(o.status.success(), "{name}: {t}");
        assert!(t.contains("no finding"), "{t}");
        assert!(t.contains("csp") && t.contains("session_store"), "{t}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_weakening_builder_fails_the_gate_and_the_report_still_writes() {
    let d = scratch("weak");
    let o = sky(&d, &["init", "app", "--production"]);
    assert!(o.status.success(), "{}", text(&o));
    let p = d.join("app");
    let main = std::fs::read_to_string(p.join("src/Main.sky")).unwrap();
    let weakened = main.replace(
        "|> App.withNotFound NotFound",
        "|> App.withNotFound NotFound\n        |> App.withRpcErrorDetail",
    );
    assert_ne!(main, weakened, "the scaffold's builder chain moved");
    std::fs::write(p.join("src/Main.sky"), weakened).unwrap();
    let o = sky(&p, &["audit", "--posture"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("MEDIUM (error_detail)"), "{t}");
    assert!(t.contains("Fix: remove `App.withRpcErrorDetail`"), "{t}");
    // The report is a file maker: exit 0 with the finding in it.
    let o = sky(&p, &["doc", "--evidence", "posture", "--out", "posture.md"]);
    assert!(o.status.success(), "{}", text(&o));
    let md = std::fs::read_to_string(p.join("posture.md")).unwrap();
    assert!(md.contains("| medium | `error_detail` |"), "{md}");
    let o = sky(&p, &["doc", "--evidence", "posture", "--format", "json"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["findings"][0]["control"], "error_detail");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_policy_requires_a_stricter_state() {
    let d = scratch("policy");
    let o = sky(&d, &["init", "app", "--production"]);
    assert!(o.status.success(), "{}", text(&o));
    let p = d.join("app");
    std::fs::write(p.join("policy.toml"), "[posture]\nconsole_auth = \"app\"\n").unwrap();
    let o = sky(&p, &["audit", "--posture", "--policy", "policy.toml"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("the policy requires console auth `app`"), "{t}");
    std::fs::write(p.join("bad.toml"), "[posture]\nconsole_auth = \"open\"\n").unwrap();
    let o = sky(&p, &["audit", "--posture", "--policy", "bad.toml"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn no_output_contains_an_environment_value() {
    let d = scratch("env");
    let o = sky(&d, &["init", "app", "--production"]);
    assert!(o.status.success(), "{}", text(&o));
    let p = d.join("app");
    // A deploy env file with planted values, ENV left out on purpose so the
    // gate has a finding to print.
    std::fs::write(
        p.join("deploy.env"),
        "SKY_ADMIN_TOKEN=planted-admin-7Q1\n\
         export DATABASE_URL=postgres://app:planted-pw-7Q2@db.internal/app\n\
         SKY_CONSOLE_AUTH=planted-mode-7Q3\n\
         SKY_CONSOLE_TOKEN=\"planted-console-7Q4\"\n\
         # ENV=planted-comment-7Q5\n",
    )
    .unwrap();
    let gate = sky(&p, &["audit", "--posture", "--env-file", "deploy.env"]);
    let gt = text(&gate);
    assert_eq!(gate.status.code(), Some(1), "ENV is not set: {gt}");
    assert!(gt.contains("HIGH (env)"), "{gt}");
    let md = sky(
        &p,
        &["doc", "--evidence", "posture", "--env-file", "deploy.env"],
    );
    let js = sky(
        &p,
        &[
            "doc",
            "--evidence",
            "posture",
            "--env-file",
            "deploy.env",
            "--format",
            "json",
        ],
    );
    for out in [gt, text(&md), text(&js)] {
        assert!(
            !out.contains("planted"),
            "a value reached the output:\n{out}"
        );
        assert!(!out.contains("7Q"), "a value reached the output:\n{out}");
    }
    // The names are used: the token and the store control read them.
    assert!(
        text(&js).contains("bearer token (value not read)"),
        "{}",
        text(&js)
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A `sky init --production` project whose `src/Main.sky` has `imports` added
/// after the `Std.App` import, `pipe` added to the `app` builder chain and
/// `defs` appended.
fn project_with(tag: &str, imports: &str, pipe: &str, defs: &str) -> (PathBuf, PathBuf) {
    let d = scratch(tag);
    let o = sky(&d, &["init", "app", "--production"]);
    assert!(o.status.success(), "{}", text(&o));
    let p = d.join("app");
    let main = std::fs::read_to_string(p.join("src/Main.sky")).unwrap();
    assert!(
        main.contains("import Std.App as App\n") && main.contains("|> App.withNotFound NotFound"),
        "the scaffold moved: {main}"
    );
    let edited = main
        .replace(
            "import Std.App as App\n",
            &format!("import Std.App as App\n{imports}"),
        )
        .replace(
            "|> App.withNotFound NotFound",
            &format!("|> App.withNotFound NotFound{pipe}"),
        );
    std::fs::write(p.join("src/Main.sky"), format!("{edited}\n{defs}")).unwrap();
    (d, p)
}

/// A builder, a URL and a builder's name in code that `main` does not reach,
/// in a comment or in a string set nothing. The old reader took them from the
/// source text and reported three findings here.
#[test]
fn a_builder_the_program_does_not_reach_does_not_count() {
    let (d, p) = project_with(
        "dead",
        "import Std.Csp as Csp\n",
        "",
        "\n-- app |> App.withCsp Csp.off\n\n\
         unused a =\n    a |> App.withRpcErrorDetail |> App.withCsp Csp.off\n\n\n\
         note =\n    \"App.withCsrf False postgres://u@db.example.com/app\"\n\n\n\
         unusedDb =\n    \"postgres://u@db.example.com/app?sslmode=disable\"\n",
    );
    let o = sky(&p, &["check"]);
    assert!(
        o.status.success(),
        "the edited app must type-check: {}",
        text(&o)
    );
    let o = sky(&p, &["audit", "--posture", "--check"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("no finding"), "{t}");
    assert!(t.contains("the strict Csp.policy"), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A builder applied in a helper the app calls counts: the helper's own
/// builder, a builder whose argument is the helper's parameter (read from
/// the call site) and one whose argument is a top-level value.
#[test]
fn a_builder_applied_through_a_helper_counts() {
    let (d, p) = project_with(
        "helper",
        "import Std.Csp as Csp\nimport Std.Hsts as Hsts\n",
        "\n        |> harden\n        |> withPolicy Csp.off\n        |> App.withHsts noHsts",
        "\nharden a =\n    a |> App.withRpcErrorDetail\n\n\n\
         withPolicy p a =\n    App.withCsp p a\n\n\n\
         noHsts =\n    Hsts.off\n",
    );
    let o = sky(&p, &["check"]);
    assert!(
        o.status.success(),
        "the edited app must type-check: {}",
        text(&o)
    );
    let o = sky(&p, &["audit", "--posture"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("(error_detail)"), "{t}");
    assert!(
        t.contains("(csp)"),
        "the parameter's argument is Csp.off: {t}"
    );
    assert!(t.contains("(hsts)"), "the value's body is Hsts.off: {t}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A program that does not type-check has no posture: the gate refuses it
/// (exit 2) and points at `sky check`.
#[test]
fn a_program_that_does_not_type_check_is_refused() {
    let (d, p) = project_with("ill", "", "", "\nbroken =\n    1 + \"x\"\n");
    let o = sky(&p, &["audit", "--posture"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(t.contains("sky check"), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}
