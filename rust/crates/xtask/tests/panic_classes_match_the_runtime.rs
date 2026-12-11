//! The docs state the panic classes the runtime names (#422).
//!
//! `AGENTS.md` said `classifyPanic` "names the eleven panic classes" while the
//! code named thirteen, and `docs/architecture/sky-stdlib-correctness.md` §2.9
//! said twelve. A count that nothing checks decays, and a wrong count in the
//! soundness claims makes a reader doubt the rest of them.
//!
//! The list comes from the code (`support/panic_classes.rs` reads the
//! `return "<Class>",` lines of `loudPanicClass` and `classifyPanic`). This
//! test fails when:
//!
//! - any live doc states a count of panic classes other than the runtime's,
//! - the class table in `sky-stdlib-correctness.md` §2.9 or in
//!   `docs/security/soundness.md` does not list exactly the runtime's classes,
//! - `AGENTS.md` (the first file every agent reads) does not state the count.
//!
//! So a class added to the runtime without a doc change fails here.

#[path = "support/panic_classes.rs"]
mod panic_classes;

use panic_classes::*;

/// The files that carry the full class table, and the line the table follows.
const TABLE_SITES: &[(&str, &str)] = &[
    (
        "docs/architecture/sky-stdlib-correctness.md",
        "**The panic classes",
    ),
    ("docs/security/soundness.md", "## Panic classes"),
];

/// The files that must state the count (not only avoid a wrong one).
const COUNT_SITES: &[&str] = &[
    "AGENTS.md",
    "docs/architecture/sky-stdlib-correctness.md",
    "docs/security/soundness.md",
];

#[test]
fn every_class_table_lists_exactly_the_runtime_classes() {
    let classes = runtime_panic_classes();
    let mut want = classes.clone();
    want.sort();
    for (file, anchor) in TABLE_SITES {
        let mut got = table_classes(&read(file), anchor, file);
        got.sort();
        let missing: Vec<_> = want.iter().filter(|c| !got.contains(c)).collect();
        let extra: Vec<_> = got.iter().filter(|c| !want.contains(c)).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{file}: the panic class table does not match the runtime \
             (loudPanicClass in runtime-go/rt/panic_loud.go + classifyPanic in \
             runtime-go/rt/panic_recover.go).\n  missing rows: {missing:?}\n  rows \
             the runtime does not name: {extra:?}\nAdd or remove the rows."
        );
    }
}

#[test]
fn every_stated_count_is_the_runtime_count() {
    let n = runtime_panic_classes().len();
    let mut wrong = Vec::new();
    for path in live_docs() {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for (count, ctx) in count_claims(&text) {
            if count != n {
                let rel = path
                    .strip_prefix(repo())
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                wrong.push(format!("{rel}: states {count}, near \"…{ctx}…\""));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "these docs state a count of panic classes that is not the runtime's {n} ({}):\n  {}",
        number_word(n),
        wrong.join("\n  ")
    );
}

#[test]
fn the_entry_docs_state_the_count() {
    let n = runtime_panic_classes().len();
    for file in COUNT_SITES {
        let claims = count_claims(&read(file));
        assert!(
            claims.iter().any(|(c, _)| *c == n),
            "{file} does not state the count of panic classes (\"{} panic classes\"); \
             it is the place a reader looks for it",
            number_word(n)
        );
    }
}

#[test]
fn the_loud_classes_are_named_as_loud() {
    // sky-stdlib-correctness.md says "The first four are the loud failures";
    // that number is a count too, so it is checked against loudPanicClass.
    let loud = loud_panic_classes();
    let text = read("docs/architecture/sky-stdlib-correctness.md");
    let phrase = format!(
        "The first {} are the loud failures",
        number_word(loud.len())
    );
    assert!(
        text.contains(&phrase),
        "sky-stdlib-correctness.md §2.9 must say \"{phrase}\": loudPanicClass names \
         {loud:?}"
    );
    // And the table lists those first, in the runtime's order.
    let rows = table_classes(&text, "**The panic classes", "sky-stdlib-correctness.md");
    assert_eq!(
        &rows[..loud.len().min(rows.len())],
        &loud[..],
        "the §2.9 table must list the loud classes first, as loudPanicClass names them"
    );
}

#[test]
fn the_count_reader_sees_a_wrong_count() {
    // The falsifier of the reader itself: a doc line in the shape AGENTS.md
    // used, with the old wrong count, split over two lines.
    let claims = count_claims(
        "`classifyPanic` in `runtime-go/rt/panic_recover.go` names the eleven panic\nclasses).",
    );
    assert_eq!(claims.len(), 1, "{claims:?}");
    assert_eq!(claims[0].0, 11);
    // A count of something else is not a claim.
    assert!(count_claims("a password of 8 chars and 2 classes").is_empty());
}
