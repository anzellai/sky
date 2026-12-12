//! The panic classes of the Go runtime, read from the code, and the claims
//! the docs make about them. Shared by `panic_classes_match_the_runtime.rs`
//! (#422) and `soundness_statement_is_complete.rs` (#419).
//!
//! The runtime is the one source. `loudPanicClass` (`runtime-go/rt/panic_loud.go`)
//! names the loud failures of well-typed code, and `classifyPanic`
//! (`runtime-go/rt/panic_recover.go`) asks it first and then names the rest,
//! `Unexpected` (no other class matched) last. A class is a string literal in a
//! `return "<Class>",` line of one of the two function bodies.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

pub fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

pub fn read(rel: &str) -> String {
    let p = repo().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The body of `func <name>(` in `src`: from the signature to the first line
/// that is exactly `}` (gofmt puts a top-level function's closing brace at
/// column 0).
fn func_body<'a>(src: &'a str, name: &str, file: &str) -> &'a str {
    let head = format!("func {name}(");
    let start = src.find(&head).unwrap_or_else(|| {
        panic!("{file} has no `{head}`: the parse is wrong, or the function moved")
    });
    let rest = &src[start..];
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("`{head}` in {file} has no closing brace at column 0"));
    &rest[..end]
}

/// Every `return "<Class>",` literal of a body, in source order.
fn returned_classes(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in body.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("return \"") else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        let class = &rest[..end];
        // `return "", ""` is "no class", not a class.
        if !class.is_empty() && !out.iter().any(|c| c == class) {
            out.push(class.to_string());
        }
    }
    out
}

/// The panic classes the runtime names: the loud ones first, then the rest of
/// `classifyPanic`, without repeats.
pub fn runtime_panic_classes() -> Vec<String> {
    let loud_src = read("runtime-go/rt/panic_loud.go");
    let rec_src = read("runtime-go/rt/panic_recover.go");
    let loud = returned_classes(func_body(&loud_src, "loudPanicClass", "panic_loud.go"));
    let rest = returned_classes(func_body(&rec_src, "classifyPanic", "panic_recover.go"));
    assert!(
        rec_src.contains("loudPanicClass(msg)"),
        "classifyPanic no longer asks loudPanicClass: the loud classes would not be \
         part of its answer, and this reader must change with it"
    );
    let mut all = loud;
    for c in rest {
        if !all.contains(&c) {
            all.push(c);
        }
    }
    assert!(
        all.len() >= 10 && all.iter().any(|c| c == "Unexpected"),
        "read only {all:?} from the runtime: the parse is wrong, not the runtime"
    );
    all
}

/// The classes `loudPanicClass` names (the loud failures of well-typed code).
pub fn loud_panic_classes() -> Vec<String> {
    let loud_src = read("runtime-go/rt/panic_loud.go");
    returned_classes(func_body(&loud_src, "loudPanicClass", "panic_loud.go"))
}

const WORDS: &[&str] = &[
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
];

/// The English word for `n` (as the docs write small counts), else the digits.
pub fn number_word(n: usize) -> String {
    WORDS
        .get(n)
        .map(|w| w.to_string())
        .unwrap_or_else(|| n.to_string())
}

fn parse_count(word: &str) -> Option<usize> {
    let w = word.to_ascii_lowercase();
    WORDS
        .iter()
        .position(|x| *x == w)
        .or_else(|| w.parse().ok())
}

/// Every count of panic classes a text states: a number word (or digits)
/// directly before `classes` or `panic classes`, with `panic` (or
/// `classifyPanic`) within 120 characters. Line breaks are folded first, so a
/// claim split over two lines is still seen. Returns `(count, context)`.
pub fn count_claims(text: &str) -> Vec<(usize, String)> {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let words: Vec<(usize, &str)> = flat
        .split(' ')
        .scan(0usize, |pos, w| {
            let at = *pos;
            *pos += w.len() + 1;
            Some((at, w))
        })
        .collect();
    let mut out = Vec::new();
    for (i, (at, w)) in words.iter().enumerate() {
        let bare = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if bare != "classes" || i == 0 {
            continue;
        }
        let mut j = i - 1;
        let prev = |k: usize| {
            words[k]
                .1
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        };
        if prev(j).eq_ignore_ascii_case("panic") && j > 0 {
            j -= 1;
        }
        let Some(n) = parse_count(prev(j)) else {
            continue;
        };
        let lo = at.saturating_sub(120);
        let hi = (*at + 120).min(flat.len());
        let lo = (0..=lo)
            .rev()
            .find(|k| flat.is_char_boundary(*k))
            .unwrap_or(0);
        let hi = (hi..=flat.len())
            .find(|k| flat.is_char_boundary(*k))
            .unwrap_or(flat.len());
        let window = &flat[lo..hi];
        if window.to_ascii_lowercase().contains("panic") {
            out.push((n, window.to_string()));
        }
    }
    out
}

/// The class names in the first column of the markdown table that follows the
/// first line of `text` containing `anchor`: rows of the shape
/// `` | `Class` | … ``. The table ends at the first line that is not a row.
pub fn table_classes(text: &str, anchor: &str, file: &str) -> Vec<String> {
    let start = text
        .find(anchor)
        .unwrap_or_else(|| panic!("{file} has no `{anchor}`: the panic class table moved"));
    let mut out = Vec::new();
    let mut in_table = false;
    for line in text[start..].lines() {
        let t = line.trim();
        if !t.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        in_table = true;
        let cell = t
            .trim_start_matches('|')
            .split('|')
            .next()
            .unwrap_or("")
            .trim();
        if let Some(name) = cell.strip_prefix('`').and_then(|c| c.strip_suffix('`')) {
            out.push(name.to_string());
        }
    }
    out
}

/// Every live markdown doc: the root `*.md`, `templates/**`, and `docs/**`
/// apart from `docs/history/` (frozen, per-version material) .
pub fn live_docs() -> Vec<PathBuf> {
    let root = repo();
    let mut out = Vec::new();
    for e in std::fs::read_dir(&root).expect("read repo root").flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "md")
            && p.file_name().is_some_and(|n| n != "CHANGELOG.md")
        {
            out.push(p);
        }
    }
    walk(&root.join("templates"), &mut out);
    walk(&root.join("docs"), &mut out);
    out.retain(|p| !p.starts_with(root.join("docs/history")));
    out.sort();
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}
