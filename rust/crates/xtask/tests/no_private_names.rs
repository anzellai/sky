//! No tracked file names a private app.
//!
//! The maintainer's private apps (and the companies behind them) are listed in
//! gitignored `*.private.md` files, never in the repo. Their names reached
//! tracked docs, a test name and test fixtures before this gate existed, and
//! removing a name after a push needs a history rewrite. This test fails on
//! any tracked file that contains one.
//!
//! The names are not in this file. It holds the SHA-256 of each lower-cased
//! name ([`NAME_HASHES`]), so the gate runs on CI, where no private file
//! exists: every word of every tracked text file (and every run of
//! hyphen-joined words, for a name such as `acme-shop`) is hashed and
//! compared. A maintainer machine may also keep the plain names, one per
//! line, in `private-names.private.md` at the repository root (gitignored by
//! `*.private.md`). When that file exists the test also searches for each
//! name as a substring, case-insensitively, and fails when a listed name has
//! no hash here (so CI would not see it): add the hash it prints.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// SHA-256 (hex) of each private name, lower-cased. Never the names.
const NAME_HASHES: &[&str] = &[
    "c3718c7572c8ddae4c032c9e13f9e387d039ebb94a7ddbbc1d8301b7ba583ae2",
    "aba59ffeed78c801695e8ac78e732500866d2b4586e3a05f758cb2c56f3e7eef",
    "f260ff99344bf54270ea22ed052eab60a5361b2b18db637e571557957efb975b",
    "cc720026530bd0ca1335c4526a8746c293d6cd726dec1eb04ec022520d041238",
    "8b4f1012aa092b2919dffd6eb5eb2f552c3211d89e7ddd04e824dee03dbda637",
    "727073f5ce4416e615128c0fa354ab3fa4eab5432d886cfb944c11395252df5c",
    "3e76501f5b99bebf391b10a89521296799f51de8f0c15d4bb745ca513655c666",
    "5ad24b3783b04aad5d8896b965f650161fb4517cb42794d946924baee54b98c8",
    "655eb13aeaf050e67ff727875074b0587d9640e0e398f1dca663908a6d0ff39f",
    "d021714d9c2ca4034bb297fbfe80979e7cd6c423dfbf7ed6386c8a3fffcb1558",
    "cf8e6e20c953b501e518b8c49bc5db443701bc9fad0c2f82555be8cbfec4dd00",
    "8a7af338c5331b8ac242a413fa78474327a09022d0b7c97f9b5e8d720188fc22",
    "1442c47327722b7b44014ff0c0b60ddaa73e3242c7220f0a33b0f469d2b1d175",
    "42cbb70074886d07d04ed75876d8a868c06b403fd69fd55991f16047d1b1196b",
    "1dee89eda26293139bd0ad126b1daefd23f928ca0c8ef6724d6deea140ed77ba",
    "197b99a967361e976278c9eb319c5c0087cb6007d41728c619b386426f472061",
    "a7af63643d946474ad31c026bafe205127a5fcd0fbd700a702caa5c3bc69040a",
];

/// The gitignored list of plain names on a maintainer machine.
const LOCAL_NAMES: &str = "private-names.private.md";

fn repo_root() -> PathBuf {
    let mut d = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    while !d.join("examples").is_dir() {
        d = d.parent().expect("repo root not found").to_path_buf();
    }
    d
}

fn sha256_hex(s: &str) -> String {
    let mut h = project::sha256::Sha256::new();
    h.update(s.as_bytes());
    h.finish().iter().map(|b| format!("{b:02x}")).collect()
}

fn tracked_files(root: &Path) -> Vec<PathBuf> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .expect("git ls-files");
    assert!(out.status.success(), "git ls-files failed");
    out.stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| root.join(String::from_utf8_lossy(p).as_ref()))
        .collect()
}

/// Every candidate word of a text: each run of `[a-z0-9]`, and each run of
/// such words joined by single hyphens (`a-b-c` gives `a`, `b`, `c`,
/// `a-b`, `b-c`, `a-b-c`). Lower-cased first.
fn candidates(text: &str, mut each: impl FnMut(&str)) {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let mut i = 0;
    while i < bytes.len() {
        if !word(bytes[i]) {
            i += 1;
            continue;
        }
        // One hyphen-joined run: parts separated by exactly one '-'.
        let mut parts: Vec<(usize, usize)> = Vec::new();
        let mut j = i;
        loop {
            let s = j;
            while j < bytes.len() && word(bytes[j]) {
                j += 1;
            }
            parts.push((s, j));
            if j + 1 < bytes.len() && bytes[j] == b'-' && word(bytes[j + 1]) {
                j += 1;
                continue;
            }
            break;
        }
        for a in 0..parts.len() {
            for b in a..parts.len().min(a + 4) {
                each(&lower[parts[a].0..parts[b].1]);
            }
        }
        i = j;
    }
}

#[test]
fn no_tracked_file_names_a_private_app() {
    let root = repo_root();
    let hashes: HashSet<&str> = NAME_HASHES.iter().copied().collect();
    let local: Vec<String> = fs::read_to_string(root.join(LOCAL_NAMES))
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_ascii_lowercase())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect()
        })
        .unwrap_or_default();
    let unhashed: Vec<String> = local
        .iter()
        .map(|n| sha256_hex(n))
        .filter(|h| !hashes.contains(h.as_str()))
        .collect();
    assert!(
        unhashed.is_empty(),
        "{LOCAL_NAMES} lists a name with no hash in NAME_HASHES, so CI would not \
         see it. Add: {unhashed:?}"
    );

    let mut hits = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for path in tracked_files(&root) {
        let Ok(bytes) = fs::read(&path) else { continue };
        if bytes.contains(&0) {
            continue; // binary
        }
        let text = String::from_utf8_lossy(&bytes);
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        for (n, line) in text.lines().enumerate() {
            let mut found = false;
            candidates(line, |w| {
                if !found && hashes.contains(sha256_hex(w).as_str()) {
                    found = true;
                }
            });
            if !found {
                let l = line.to_ascii_lowercase();
                found = local.iter().any(|name| l.contains(name.as_str()));
            }
            if found && seen.insert(format!("{rel}:{}", n + 1)) {
                hits.push(format!("{rel}:{}", n + 1));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "{} tracked line(s) name a private app. Write a public description \
         instead (\"clinical management production platform\", \"ecommerce \
         production webapp\", \"mobile + ipad QA networking app\", or \"a private \
         app\"):\n  {}",
        hits.len(),
        hits.join("\n  ")
    );
}

/// The word splitter finds a name inside punctuation, camel case and
/// hyphenated runs, and the hash list is lower-case hex of the right length.
#[test]
fn the_word_splitter_and_the_hash_list_are_sound() {
    let mut got = Vec::new();
    candidates("See Dev.Example-App_x, acme-shop-v2.", |w| {
        got.push(w.to_string())
    });
    for want in [
        "dev",
        "example",
        "example-app",
        "app",
        "x",
        "acme-shop",
        "acme-shop-v2",
        "shop-v2",
    ] {
        assert!(got.iter().any(|g| g == want), "{want} missing from {got:?}");
    }
    assert_eq!(
        sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    for h in NAME_HASHES {
        assert!(
            h.len() == 64
                && h.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{h}"
        );
    }
}
