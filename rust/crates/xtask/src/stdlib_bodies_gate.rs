//! `xtask stdlib-bodies` — every stdlib module BODY type-checks.
//!
//! A build trusts the stdlib's signatures and never type-checks its bodies
//! (`project::build` checks only `check_ids`: the project, its path
//! dependencies and its `.skydeps` packages). This gate runs the checker a
//! user module gets over every `sky-stdlib/` module, so an ill-typed stdlib
//! body fails CI instead of shipping. The logic is `ty::stdlib_bodies`; the
//! per-commit face of the same check is `cargo test -p ty --test stdlib_bodies`.

use std::path::Path;

/// The number of stdlib modules the gate must check. EXACT, never `>=`: a
/// module that stops loading (or a new one) moves it, so the gate cannot go
/// quietly vacuous.
///
/// 127 on the v0.28.0 branch: main's 113 plus its 14 Std.Ai modules
/// (Cloud.Google, Dataset, Dataset.Scrub, Dataset.Synthetic, Device, Endpoint,
/// Eval, Failure, Local, Pipeline, Registry, Serve, Store, Train). 128 with
/// Sky.Core.Array (v0.29.0). 132 with Std.Xml, Std.Xml.Decode, Std.Xml.Encode
/// and Std.Zip (v0.29.0). 134 with Std.Office.Xlsx and Std.Office.Docx
/// (v0.29.0). 135 with Std.Image.Canvas (v0.29.0). 136 with Std.Admission
/// (v0.30.0). 137 with Std.Breaker
/// (v0.30.0). 140 with Std.I18n, Std.I18n.Format and Std.Html.Document (v0.31.0).
/// 142 with Std.Csp and Std.Hsts (v0.33.0, measured 2026-12-03). 143 with
/// Std.Crypto.Kx.Hybrid (v0.33.0, measured 2026-12-04 by the `stdlib-bodies`
/// gate). 144 with Std.Session (v0.33.0, measured 2026-12-04 by the
/// `stdlib-bodies` gate). 147 with Std.Audit (#410), Std.Auth.Totp and
/// Std.Auth.Passkey (#411) (v0.34.0, measured 2026-12-11 by the
/// `stdlib-bodies` gate). 148 with Sky.Core.Http.Origin (v0.35.6).
pub const EXPECTED_MODULES: u64 = 148;

/// `(passed, assertions, detail)`. One assertion per module checked.
pub fn check_body(root: &Path) -> (bool, u64, String) {
    let report = ty::stdlib_bodies::check_repo_stdlib(root);
    let assertions = report.modules.len() as u64;
    if !report.clean() {
        return (
            false,
            assertions,
            format!(
                "{} stdlib body error(s), {} stale allowance(s):\n{}",
                report.error_count(),
                report.stale_allowances.len(),
                report.render()
            ),
        );
    }
    (
        true,
        assertions,
        format!("{assertions} stdlib module(s), every body type-checks"),
    )
}

pub fn run(_args: &[String], root: &Path) -> i32 {
    let (passed, assertions, detail) = check_body(root);
    println!("stdlib-bodies: {detail}");
    if !passed {
        return 1;
    }
    if assertions != EXPECTED_MODULES {
        println!(
            "stdlib-bodies: checked {assertions} module(s), expected exactly \
             {EXPECTED_MODULES}; update EXPECTED_MODULES when a stdlib module \
             is added or removed"
        );
        return 1;
    }
    0
}
