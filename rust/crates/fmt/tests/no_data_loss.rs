//! `sky fmt` never loses data (#251): a property over every tracked `.sky`
//! file in the repository (the `corpus/` included) and over mutated copies of
//! them.
//!
//! For each input, the formatted output must:
//!
//! 1. hold exactly the non-whitespace characters of the input (the same
//!    multiset: no character dropped, added or changed; whitespace is the
//!    only thing the formatter may change),
//! 2. hold every comment of the input, byte for byte, as many times as the
//!    input does, and
//! 3. format to itself (idempotent).
//!
//! The mutations are the edits that once lost code: a block comment whose
//! delimiters sit on their own lines around a run of lines (what an editor's
//! "toggle block comment" writes with `{-\n` / `\n-}` tokens, the Helix
//! setting in `docs/tooling/lsp.md`), a block comment inside a line, and a
//! trailing line comment at the end of a line. Positions come from a fixed
//! seed, so a failure reproduces.

use base::FileId;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use syntax::{parse, SyntaxKind};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() && dir.join("corpus").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "no repo root above CARGO_MANIFEST_DIR");
    }
}

/// Every tracked `.sky` file. `git` is a hard prerequisite: an empty list
/// would make the property pass having checked nothing.
fn tracked_sky_files(root: &Path) -> Vec<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--", "*.sky"])
        .output()
        .expect("`git` is required to list the tracked .sky files (install git)");
    assert!(out.status.success(), "git ls-files failed");
    let files: Vec<PathBuf> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| root.join(String::from_utf8_lossy(p).as_ref()))
        .filter(|p| p.is_file())
        .collect();
    assert!(files.len() > 500, "only {} tracked .sky files", files.len());
    assert!(
        files.iter().any(|f| f.starts_with(root.join("corpus"))),
        "the corpus is not in the list"
    );
    files
}

fn non_whitespace(s: &str) -> BTreeMap<char, usize> {
    let mut m = BTreeMap::new();
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        *m.entry(c).or_insert(0) += 1;
    }
    m
}

fn comments(s: &str) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for e in parse(s, FileId(0)).syntax().descendants_with_tokens() {
        if let Some(t) = e.into_token() {
            if matches!(t.kind(), SyntaxKind::LineComment | SyntaxKind::BlockComment) {
                *m.entry(t.text().to_string()).or_insert(0) += 1;
            }
        }
    }
    m
}

/// The difference of two character multisets, for the failure message.
fn char_diff(a: &BTreeMap<char, usize>, b: &BTreeMap<char, usize>) -> String {
    let mut lost = String::new();
    let mut added = String::new();
    for (c, &n) in a {
        let m = b.get(c).copied().unwrap_or(0);
        if n > m {
            lost.push_str(&format!("{c:?}x{} ", n - m));
        }
    }
    for (c, &m) in b {
        let n = a.get(c).copied().unwrap_or(0);
        if m > n {
            added.push_str(&format!("{c:?}x{} ", m - n));
        }
    }
    format!("lost [{lost}] added [{added}]")
}

/// Check the three properties for one input; `None` when they hold.
fn violation(src: &str) -> Option<String> {
    let out = fmt::format_source(src);
    let (a, b) = (non_whitespace(src), non_whitespace(&out));
    if a != b {
        return Some(format!("characters changed: {}", char_diff(&a, &b)));
    }
    if comments(src) != comments(&out) {
        return Some("a comment changed".to_string());
    }
    if fmt::format_source(&out) != out {
        return Some("not idempotent".to_string());
    }
    None
}

/// A small fixed-seed generator (64-bit LCG), so positions reproduce.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}

/// The mutated copies of `src`.
fn mutations(src: &str, rng: &mut Rng) -> Vec<(String, String)> {
    let lines: Vec<&str> = src.split('\n').collect();
    let mut out = Vec::new();
    if lines.len() < 4 {
        return out;
    }
    let clean = |l: &str| !l.contains("{-") && !l.contains("-}") && !l.contains("\"\"\"");
    // A block comment around a run of whole lines, delimiters on their own
    // lines (`{-\n` before, `\n-}` after).
    for _ in 0..2 {
        let a = 1 + rng.below(lines.len() - 2);
        let b = (a + rng.below(4)).min(lines.len() - 1);
        if !lines[a..=b].iter().all(|l| clean(l)) {
            continue;
        }
        let mut v: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        v[a] = format!("{{-\n{}", v[a]);
        v[b] = format!("{}\n-}}", v[b]);
        out.push((
            format!("block comment around lines {}..{}", a + 1, b + 1),
            v.join("\n"),
        ));
    }
    // A multi-line block comment that starts and ends inside lines.
    {
        let a = 1 + rng.below(lines.len() - 2);
        let b = (a + 1 + rng.below(3)).min(lines.len() - 1);
        if lines[a..=b].iter().all(|l| clean(l)) && lines[a].is_ascii() && lines[b].is_ascii() {
            let mut v: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
            let ca = rng.below(v[a].len() + 1);
            let cb = rng.below(v[b].len() + 1);
            v[a].insert_str(ca, "{-\n");
            v[b].insert_str(cb, "\n-}");
            out.push((
                format!("block comment from {}:{} to {}:{}", a + 1, ca, b + 1, cb),
                v.join("\n"),
            ));
        }
    }
    // Trailing line comments at the end of a few lines with code.
    {
        let mut v: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        let mut at = Vec::new();
        for _ in 0..3 {
            let i = rng.below(lines.len());
            if !lines[i].trim().is_empty() && clean(lines[i]) && !lines[i].contains("--") {
                v[i].push_str(&format!(" -- note {i}"));
                at.push(i + 1);
            }
        }
        if !at.is_empty() {
            out.push((format!("trailing comments on lines {at:?}"), v.join("\n")));
        }
    }
    // A one-line block comment inside a line.
    {
        let i = rng.below(lines.len());
        if clean(lines[i]) && lines[i].is_ascii() && !lines[i].trim().is_empty() {
            let mut v: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
            let c = rng.below(v[i].len() + 1);
            v[i].insert_str(c, " {- inline -} ");
            out.push((
                format!("inline block comment at {}:{}", i + 1, c),
                v.join("\n"),
            ));
        }
    }
    out
}

#[test]
fn formatting_any_tracked_file_or_mutation_keeps_every_character_and_comment() {
    let root = repo_root();
    let files = tracked_sky_files(&root);
    let mut rng = Rng(0x5eed_0251);
    let mut failures = Vec::new();
    let mut checked = 0usize;
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let rel = f.strip_prefix(&root).unwrap_or(f).display().to_string();
        checked += 1;
        if let Some(why) = violation(&src) {
            failures.push(format!("{rel}: {why}"));
        }
        for (what, m) in mutations(&src, &mut rng) {
            checked += 1;
            if let Some(why) = violation(&m) {
                failures.push(format!("{rel} with a {what}: {why}"));
            }
        }
    }
    assert!(checked > files.len(), "no mutation was checked");
    assert!(
        failures.is_empty(),
        "{} of {checked} inputs lost data:\n{}",
        failures.len(),
        failures
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// #251 as reported: an editor's block-comment toggle wraps code in `{-\n` /
/// `\n-}`, and formatting must keep the commented-out code.
#[test]
fn a_block_comment_with_newlines_keeps_the_code_inside_it() {
    let cases = [
        "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n{-\nhelper x =\n    x + 1\n-}\n\nmain =\n    println \"hi\"\n",
        "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n\nmain =\n    let\n{-\n        y = 2\n-}\n        x = 1\n    in\n    println \"hi\"\n",
        "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n\nmain =\n    println {-\n    \"old\"\n    -} \"hi\"\n",
        "module Main exposing (main)\n\n{-\nimport Std.Log exposing (info)\n-}\nimport Std.Log exposing (println)\n\n\nmain =\n    println \"hi\"\n",
        "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n\nmain =\n    case 1 of\n{-\n        0 -> 1\n-}\n        _ -> println \"hi\"\n",
    ];
    for src in cases {
        assert_eq!(violation(src), None, "{src}");
    }
}

/// A file that does not parse is given back byte for byte. Error recovery
/// supplies a missing `)` with no `ERROR` node, and the formatter used to
/// print the recovered tree, adding the `)` to the file.
#[test]
fn a_file_that_does_not_parse_is_given_back_unchanged() {
    let src = "module Main exposing (main)\n\n\nmain =\n    f\n        (g\n{-\n            (h x)\n-}\n            y\n";
    assert_eq!(fmt::format_source(src), src);
    let src = "module Main exposing (main)\nmain = ((((1))\n";
    assert_eq!(fmt::format_source(src), src);
}
