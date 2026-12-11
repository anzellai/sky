//! #399: `sky doc --evidence sbom` on a real build.
//!
//! * The CycloneDX 1.6 and SPDX 2.3 output validate against the published
//!   schemas (tests/fixtures/schemas).
//! * Completeness: every module `go version -m` reads from the built binary
//!   (the ground truth, the Go toolchain's own reader) is in each SBOM.
//! * The falsifier: the same check on an SBOM with one module removed fails
//!   and names the module, so the check is able to fail.
//! * Two runs on one build give the same bytes; `--timestamp` adds a time.
//! * An unknown kind is a usage error that suggests the closest kind, and a
//!   project with no build is refused, naming the fix.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

const SKY: &str = env!("CARGO_BIN_EXE_sky");

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sky-399-sbom-{tag}-{}", std::process::id()));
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
        "name = \"sbomhello\"\nversion = \"0.3.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/Main.sky"),
        "module Main exposing (main)\n\nimport Sky.Core.Prelude exposing (..)\nimport Std.Log exposing (println)\n\n\nmain =\n    println \"hi\"\n",
    )
    .unwrap();
}

/// Validate `doc` against the schema at `id`, with the other schema files
/// loaded under their published URLs.
pub fn validate(doc: &serde_json::Value, id: &str) -> Result<(), String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/schemas");
    let load = |f: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join(f)).unwrap()).unwrap()
    };
    let mut schemas = boon::Schemas::new();
    let mut c = boon::Compiler::new();
    for (url, file) in [
        (
            "http://cyclonedx.org/schema/bom-1.6.schema.json",
            "bom-1.6.schema.json",
        ),
        (
            "http://cyclonedx.org/schema/spdx.schema.json",
            "spdx.schema.json",
        ),
        (
            "http://cyclonedx.org/schema/jsf-0.82.schema.json",
            "jsf-0.82.schema.json",
        ),
        ("http://spdx.org/rdf/terms/2.3", "spdx-schema.json"),
        (
            "https://github.com/openvex/spec/openvex_json_schema_0.2.0.json",
            "openvex_json_schema.json",
        ),
    ] {
        c.add_resource(url, load(file)).map_err(|e| e.to_string())?;
    }
    let idx = c.compile(id, &mut schemas).map_err(|e| format!("{e:#}"))?;
    schemas.validate(doc, idx).map_err(|e| format!("{e:#}"))
}

fn go_purl(path: &str, version: &str) -> String {
    let enc = |s: &str| {
        s.chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' | '~' | '/' => c.to_string(),
                _ => format!("%{:02X}", c as u32),
            })
            .collect::<String>()
    };
    format!("pkg:golang/{}@{}", enc(path), enc(version))
}

fn purls(doc: &serde_json::Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for c in doc["components"].as_array().cloned().unwrap_or_default() {
        if let Some(p) = c["purl"].as_str() {
            out.insert(p.to_string());
        }
    }
    for p in doc["packages"].as_array().cloned().unwrap_or_default() {
        for r in p["externalRefs"].as_array().cloned().unwrap_or_default() {
            if let Some(l) = r["referenceLocator"].as_str() {
                out.insert(l.to_string());
            }
        }
    }
    out
}

/// `(path, version)` of each `dep` line of `go version -m <bin>`.
fn go_version_m(bin: &Path) -> Vec<(String, String)> {
    let o = Command::new("go")
        .args(["version", "-m"])
        .arg(bin)
        .output()
        .expect("go version -m");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.trim_start().split('\t').collect();
            (f.first() == Some(&"dep")).then(|| (f[1].to_string(), f[2].to_string()))
        })
        .collect()
}

fn gaps(doc: &serde_json::Value, used: &[(String, String)]) -> Vec<String> {
    let p = purls(doc);
    used.iter()
        .filter(|(m, v)| !p.contains(&go_purl(m, v)))
        .map(|(m, v)| format!("{m}@{v}"))
        .collect()
}

#[test]
fn unknown_kind_and_missing_build_are_refused() {
    let d = scratch("usage");
    hello(&d);
    let o = sky(&d, &["doc", "--evidence", "sbon"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(t.contains("Did you mean `sbom`?"), "{t}");
    let o = sky(&d, &["doc", "--evidence", "pack"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("not yet implemented"), "{}", text(&o));
    let o = sky(&d, &["doc", "--evidence", "sbom"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("build the app first"), "{t}");
    let o = sky(&d, &["doc", "--evidence", "sbom", "--format", "xml"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_built_app_gets_a_complete_valid_deterministic_sbom() {
    if !required(Need::Go, go_on_path()) {
        return;
    }
    let d = scratch("build");
    hello(&d);
    let o = sky(&d, &["build"]);
    assert!(o.status.success(), "sky build: {}", text(&o));
    let bin = d.join("sky-out/app");
    assert!(bin.is_file());

    let o = sky(&d, &["doc", "--evidence", "sbom", "--out", "a.cdx.json"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = sky(&d, &["doc", "--evidence", "sbom", "--out", "b.cdx.json"]);
    assert!(o.status.success(), "{}", text(&o));
    let a = std::fs::read_to_string(d.join("a.cdx.json")).unwrap();
    let b = std::fs::read_to_string(d.join("b.cdx.json")).unwrap();
    assert_eq!(a, b, "the same build must give the same bytes");
    assert!(!a.contains("\"timestamp\""), "no time unless --timestamp");

    let o = sky(
        &d,
        &[
            "doc",
            "--evidence",
            "sbom",
            "--format",
            "spdx",
            "--out",
            "a.spdx.json",
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
    let s = std::fs::read_to_string(d.join("a.spdx.json")).unwrap();
    let o = sky(&d, &["doc", "--evidence", "sbom", "--format", "spdx"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        s,
        "stdout = --out bytes"
    );

    let cdx: serde_json::Value = serde_json::from_str(&a).unwrap();
    let spdx: serde_json::Value = serde_json::from_str(&s).unwrap();
    validate(&cdx, "http://cyclonedx.org/schema/bom-1.6.schema.json")
        .unwrap_or_else(|e| panic!("CycloneDX 1.6 schema: {e}\n{a}"));
    validate(&spdx, "http://spdx.org/rdf/terms/2.3")
        .unwrap_or_else(|e| panic!("SPDX 2.3 schema: {e}\n{s}"));
    assert_eq!(cdx["specVersion"], "1.6");
    assert_eq!(spdx["spdxVersion"], "SPDX-2.3");

    // Completeness against the Go toolchain's own reader.
    let used = go_version_m(&bin);
    assert!(
        used.len() > 3,
        "the runtime links several modules: {used:?}"
    );
    assert_eq!(
        gaps(&cdx, &used),
        Vec::<String>::new(),
        "CycloneDX misses modules"
    );
    assert_eq!(
        gaps(&spdx, &used),
        Vec::<String>::new(),
        "SPDX misses modules"
    );

    // The falsifier: drop one module and the same check fails, naming it.
    let (m, v) = used[0].clone();
    let mut cut = cdx.clone();
    cut["components"]
        .as_array_mut()
        .unwrap()
        .retain(|c| c["purl"].as_str() != Some(go_purl(&m, &v).as_str()));
    assert_eq!(gaps(&cut, &used), vec![format!("{m}@{v}")]);
    let mut cut = spdx.clone();
    cut["packages"].as_array_mut().unwrap().retain(|p| {
        p["externalRefs"][0]["referenceLocator"].as_str() != Some(go_purl(&m, &v).as_str())
    });
    assert_eq!(gaps(&cut, &used), vec![format!("{m}@{v}")]);

    // The binary is listed with its SHA-256; the Sky toolchain, the Go
    // toolchain and stdlib, and the runtime are named.
    let o = Command::new("shasum")
        .args(["-a", "256"])
        .arg(&bin)
        .output();
    if let Ok(o) = o {
        if o.status.success() {
            let h = String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()
                .unwrap()
                .to_string();
            assert!(a.contains(&h), "the binary's SHA-256 is listed");
            assert!(s.contains(&h), "the binary's SHA-256 is listed (SPDX)");
        }
    }
    assert!(a.contains("\"name\": \"sky-runtime\""), "{a}");
    assert!(a.contains("pkg:golang/std@go1."), "{a}");
    assert!(a.contains("pkg:github/anzellai/sky@v"), "{a}");
    assert_eq!(cdx["metadata"]["component"]["name"], "sbomhello");
    // A module that declares its licence has it.
    assert!(
        a.contains("\"expression\": \"BSD-3-Clause\""),
        "at least one runtime module is BSD-3-Clause (golang.org/x/…): {a}"
    );

    let o = sky(&d, &["doc", "--evidence", "sbom", "--timestamp"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("\"timestamp\""));
    let _ = std::fs::remove_dir_all(&d);
}
