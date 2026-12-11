//! `docs/security/soundness.md` lists every place well-typed Sky can still
//! fail at run time (#419). A list like that is only worth reading while it is
//! complete, so this test ties it to the sources that define the places:
//!
//! - its origin table covers every runtime-narrowing origin of doc 14 §3
//!   (`docs/rust-rewrite/14-runtime-narrowing-taxonomy.md`, the floor
//!   authority) and every origin `rust/crates/xtask/coerce_floor.golden`
//!   names, and names no origin doc 14 does not have,
//! - every row of every table names a gate, and every gate file it names
//!   exists (a renamed or deleted test makes the row a claim with no gate),
//! - every harness gate it names is registered,
//! - `sky-stdlib-correctness.md` and `docs/security/README.md` link it.
//!
//! The panic class table is checked against the runtime by
//! `panic_classes_match_the_runtime.rs` (#422).

#[path = "support/panic_classes.rs"]
mod panic_classes;

use panic_classes::{read, repo};
use std::collections::BTreeSet;

const DOC: &str = "docs/security/soundness.md";

/// Every `R<n>` token of `text` (an `R` not preceded by a letter or digit,
/// then digits).
fn origins_in(text: &str) -> BTreeSet<String> {
    let b = text.as_bytes();
    let mut out = BTreeSet::new();
    for i in 0..b.len() {
        if b[i] != b'R' || (i > 0 && b[i - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let digits: String = text[i + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        let after = text[i + 1 + digits.len()..].chars().next();
        if after.is_some_and(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        out.insert(format!("R{digits}"));
    }
    out
}

/// The text of the section that starts at the heading `head` and ends at the
/// next heading of the same or a higher level.
fn section<'a>(text: &'a str, head: &str, file: &str) -> &'a str {
    let start = text
        .find(head)
        .unwrap_or_else(|| panic!("{file} has no `{head}` section"));
    let level = head.chars().take_while(|c| *c == '#').count();
    let rest = &text[start + head.len()..];
    let mut end = rest.len();
    let mut pos = 0;
    for line in rest.split_inclusive('\n') {
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if hashes > 0 && hashes <= level && line[hashes..].starts_with(' ') {
            end = pos;
            break;
        }
        pos += line.len();
    }
    &rest[..end]
}

/// The data rows of every markdown table in `text`, as cells.
fn table_rows(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('|'))
        .filter(|l| !l.starts_with("|---") && !l.starts_with("| Class |"))
        .filter(|l| !l.starts_with("| Origin |") && !l.starts_with("| Surface |"))
        .map(|l| {
            l.trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_string())
                .collect()
        })
        .collect()
}

/// The backticked spans of a cell.
fn code_spans(cell: &str) -> Vec<String> {
    cell.split('`')
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, s)| s.to_string())
        .collect()
}

#[test]
fn the_origin_table_covers_doc_14_and_the_coerce_floor_golden() {
    let doc = read(DOC);
    let table = section(&doc, "## Runtime narrowing origins", DOC);
    let listed: BTreeSet<String> = table_rows(table)
        .iter()
        .filter_map(|r| r.first())
        .flat_map(|c| code_spans(c))
        .filter(|s| s.starts_with('R'))
        .collect();

    let d14_file = "docs/rust-rewrite/14-runtime-narrowing-taxonomy.md";
    let d14 = read(d14_file);
    let catalogue: BTreeSet<String> = section(&d14, "## 3. The origin catalogue", d14_file)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("| **R"))
        .filter_map(|l| l.split("**").next())
        .map(|n| format!("R{n}"))
        .collect();
    assert!(
        catalogue.len() >= 12,
        "read only {catalogue:?} from doc 14 §3: the parse is wrong, not the doc"
    );

    let golden = origins_in(&read("rust/crates/xtask/coerce_floor.golden"));
    assert!(
        !golden.is_empty(),
        "coerce_floor.golden names no R origin: the parse is wrong"
    );

    let missing_d14: Vec<_> = catalogue.difference(&listed).collect();
    let missing_golden: Vec<_> = golden.difference(&listed).collect();
    let unknown: Vec<_> = listed.difference(&catalogue).collect();
    assert!(
        missing_d14.is_empty() && missing_golden.is_empty() && unknown.is_empty(),
        "{DOC} \"## Runtime narrowing origins\" is out of step:\n  \
         doc 14 §3 origins with no row: {missing_d14:?}\n  \
         coerce_floor.golden origins with no row: {missing_golden:?}\n  \
         rows doc 14 §3 does not catalogue: {unknown:?}"
    );
}

#[test]
fn every_row_names_a_gate_that_exists() {
    let doc = read(DOC);
    let registry = read("rust/crates/xtask/src/harness/registry.rs");
    let mut problems = Vec::new();
    let mut rows = 0;
    for head in [
        "## Panic classes",
        "## Runtime narrowing origins",
        "## Surfaces where data from outside meets a type",
    ] {
        for row in table_rows(section(&doc, head, DOC)) {
            rows += 1;
            let name = row.first().cloned().unwrap_or_default();
            let gate = row.last().cloned().unwrap_or_default();
            let paths: Vec<String> = code_spans(&gate)
                .into_iter()
                .filter(|s| s.contains('/'))
                .collect();
            if paths.is_empty() {
                problems.push(format!("{head} / {name}: names no gate file"));
            }
            for p in &paths {
                if !repo().join(p).exists() {
                    problems.push(format!("{head} / {name}: `{p}` does not exist"));
                }
            }
            // `harness gate `<name>`` must be a registered harness gate.
            for part in gate.split("harness gate `").skip(1) {
                let gname = part.split('`').next().unwrap_or("");
                if !registry.contains(&format!("name: \"{gname}\"")) {
                    problems.push(format!(
                        "{head} / {name}: harness gate `{gname}` is not registered in \
                         rust/crates/xtask/src/harness/registry.rs"
                    ));
                }
            }
        }
    }
    assert!(rows >= 30, "read only {rows} rows: the parse is wrong");
    assert!(
        problems.is_empty(),
        "{DOC}: every surface needs a gate that exists:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn the_correctness_and_security_docs_link_it() {
    for (file, link) in [
        (
            "docs/architecture/sky-stdlib-correctness.md",
            "security/soundness.md",
        ),
        ("docs/security/README.md", "soundness.md"),
    ] {
        assert!(
            read(file).contains(link),
            "{file} must link the soundness statement ({link})"
        );
    }
}

#[test]
fn the_origin_reader_sees_tokens_and_skips_words() {
    let got = origins_in("R1, (R12 via R1), R10/R11, ROW, aR2, R3x");
    let want: BTreeSet<String> = ["R1", "R10", "R11", "R12"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(got, want);
}
