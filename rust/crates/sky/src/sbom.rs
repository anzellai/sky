//! `sky doc --evidence sbom` (#399): a CycloneDX 1.6 or SPDX 2.3 SBOM of an
//! app build.
//!
//! The source of truth is the build itself. Each Go binary the build wrote
//! (the server, a Sky.Spa backend, the `js/wasm` client) carries the list of
//! modules its linker used (`goinfo`), and the SBOM lists exactly those, so
//! it cannot name a module the app does not ship or miss one it does. Each
//! Go module is marked with where it comes from: the Sky runtime (the
//! embedded `runtime-go/go.mod`), a `sky add` module (`[go.dependencies]` in
//! `sky.toml`), or a module those bring in.
//!
//! Besides the Go modules, the SBOM lists the Sky toolchain (version and
//! commit), the Sky runtime, the Go toolchain and its standard library, each
//! file the build wrote with its SHA-256 (the binaries, the wasm client and
//! its JS and CSS), the embedded PostgreSQL bundle with a link to its own
//! SBOM when `sky build --embed` staged one, and each `.skydeps` Sky package.
//! A licence is named when the module declares one (`licences`).
//!
//! The output is deterministic: components are sorted, the serial number and
//! the SPDX namespace are derived from the content, and no time is written
//! unless `--timestamp` asks for it. SPDX 2.3 requires a creation time: it is
//! the modification time of the build's main binary, so the same build gives
//! the same bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::goinfo::{self, BuildInfo};

/// What a component is in the build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ArtefactKind {
    /// A native Go binary (`sky-out/app`).
    Binary,
    /// The Sky.Spa client (`main.<hash>.wasm`).
    Wasm,
    /// A JS, CSS or HTML file the client loads.
    Asset,
}

/// One file the build wrote.
#[derive(Clone, Debug)]
pub struct Artefact {
    /// Path relative to the project root, with `/`.
    pub rel: String,
    pub sha256: String,
    pub kind: ArtefactKind,
    pub info: Option<BuildInfo>,
}

/// One Go module linked into at least one binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoModule {
    pub path: String,
    pub version: String,
    pub sum: Option<String>,
    /// `runtime`, `sky-add` or `transitive` (a runtime module may also be a
    /// `sky add` one).
    pub origins: Vec<&'static str>,
    pub licence: Option<String>,
    /// The replacement module (`path version`), if the build replaced it.
    pub replaced_by: Option<String>,
    /// The artefacts that link it.
    pub linked_into: BTreeSet<String>,
}

/// The embedded PostgreSQL bundle `sky build --embed` staged.
#[derive(Clone, Debug)]
pub struct PgBundle {
    pub rel: String,
    pub version: String,
    pub platform: String,
    pub sha256: String,
}

/// Everything the SBOM lists.
#[derive(Clone, Debug)]
pub struct Inventory {
    pub app_name: String,
    pub app_version: String,
    pub sky_version: String,
    /// The commit of a source build of `sky`; empty for a release.
    pub sky_commit: String,
    /// Each Go release a binary was built with (normally one).
    pub go_versions: Vec<String>,
    pub artefacts: Vec<Artefact>,
    pub modules: Vec<GoModule>,
    /// `.skydeps` packages: (name, version).
    pub sky_packages: Vec<(String, String)>,
    pub postgres: Option<PgBundle>,
    /// RFC 3339 time, only with `--timestamp`.
    pub timestamp: Option<String>,
    /// SPDX `created`: the main binary's modification time (or the timestamp).
    pub created: String,
}

/// A package URL for a Go module. `+` and `@`-free path segments are kept;
/// the version is percent-encoded where purl requires it.
pub fn go_purl(path: &str, version: &str) -> String {
    let enc = |s: &str| {
        s.chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' | '~' | '/' => c.to_string(),
                _ => format!("%{:02X}", c as u32),
            })
            .collect::<String>()
    };
    if version.is_empty() {
        format!("pkg:golang/{}", enc(path))
    } else {
        format!("pkg:golang/{}@{}", enc(path), enc(version))
    }
}

// ── Collecting the inventory ────────────────────────────────────────────────

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// The module paths the embedded Sky runtime requires (its `go.mod`).
pub fn runtime_requires() -> BTreeSet<String> {
    let src = ffi::assets::embedded_runtime()
        .and_then(|d| d.get_file("runtime-go/go.mod"))
        .and_then(|f| f.contents_utf8())
        .unwrap_or_default();
    go_mod_requires(src)
}

/// The required module paths of a `go.mod` text.
pub fn go_mod_requires(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut block = false;
    for line in src.lines() {
        let t = line.split("//").next().unwrap_or("").trim();
        if t.starts_with("require (") {
            block = true;
            continue;
        }
        if block && t == ")" {
            block = false;
            continue;
        }
        let item = if block {
            Some(t)
        } else {
            t.strip_prefix("require ")
        };
        if let Some(p) = item.and_then(|i| i.split_whitespace().next()) {
            if !p.is_empty() {
                out.insert(p.to_string());
            }
        }
    }
    out
}

/// The `[go.dependencies]` module paths of `sky.toml` (the `sky add` modules).
pub fn declared_go_deps(root: &Path) -> Vec<String> {
    let Ok(src) = std::fs::read_to_string(root.join("sky.toml")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut inside = false;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            let h = t.trim_matches(|c| c == '[' || c == ']').trim_matches('"');
            inside = h == "go.dependencies";
            continue;
        }
        if !inside || t.starts_with('#') {
            continue;
        }
        if let Some((k, _)) = t.split_once('=') {
            let k = k.trim().trim_matches('"');
            if !k.is_empty() {
                out.push(k.to_string());
            }
        }
    }
    out
}

fn is_go_binary(p: &Path) -> bool {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == "app" || name == "app.exe"
}

fn walk_dist(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "node_modules" || name == ".skydeps" {
            continue;
        }
        if p.is_dir() {
            if name == "dist" {
                collect_assets(&p, out);
            } else {
                walk_dist(&p, depth + 1, out);
            }
        }
    }
}

fn collect_assets(dist: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dist) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_assets(&p, out);
            continue;
        }
        let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
        // `.br` / `.gz` are compressed copies of a listed file.
        if matches!(ext, "wasm" | "js" | "mjs" | "css" | "html") {
            out.push(p);
        }
    }
}

/// The files the last build of `root` wrote: each generated module's binary,
/// and for a Sky.Spa app the client's wasm and its assets.
pub fn build_outputs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for m in crate::audit::generated_modules(root, &["sky-out"]) {
        if let Ok(rd) = std::fs::read_dir(&m.dir) {
            for e in rd.flatten() {
                if e.path().is_file() && is_go_binary(&e.path()) {
                    out.push(e.path());
                }
            }
        }
    }
    for base in [".split", ".skyapp"] {
        walk_dist(&root.join(base), 0, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

fn pg_bundle(root: &Path) -> Option<PgBundle> {
    let mut found = None;
    for m in crate::audit::generated_modules(root, &["sky-out"]) {
        let p = m.dir.join(project::EMBEDDED_BUNDLE_FILENAME);
        if p.is_file() {
            found = Some((m.dir.clone(), p));
            break;
        }
    }
    let (dir, p) = found?;
    let bytes = std::fs::read(&p).ok()?;
    // The stamp names the archive the copy came from:
    // `.../postgres-<version>-<platform>.tar.gz`.
    let stamp = std::fs::read_to_string(dir.join(".sky-postgres-bundle")).unwrap_or_default();
    let (mut version, mut platform) = (String::new(), String::new());
    for tok in stamp.split(|c: char| c == '/' || c == '\\' || c.is_whitespace()) {
        if let Some(rest) = tok
            .strip_prefix("postgres-")
            .and_then(|r| r.strip_suffix(".tar.gz"))
        {
            if let Some((v, plat)) = rest.split_once('-') {
                version = v.to_string();
                platform = plat.to_string();
            }
        }
    }
    if version.is_empty() {
        version = crate::db_provision::DEFAULT_PG_VERSION.to_string();
    }
    Some(PgBundle {
        rel: rel(root, &p),
        version,
        platform,
        sha256: crate::db_provision::sha256_hex(&bytes),
    })
}

fn sky_packages(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root.join(".skydeps")) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() || !p.join("sky.toml").is_file() {
            continue;
        }
        let dir_name = e.file_name().to_string_lossy().to_string();
        let name = project::sky_toml_project_key(&p, "name", &dir_name);
        let version = project::sky_toml_project_key(&p, "version", "");
        out.push((name, version));
    }
    out.sort();
    out
}

/// Read the build of `root` into an inventory. `Err` when there is no build.
pub fn collect(
    root: &Path,
    sky_version: &str,
    sky_commit: &str,
    modcache: Option<&Path>,
    timestamp: Option<String>,
) -> Result<Inventory, String> {
    let outputs = build_outputs(root);
    if !outputs.iter().any(|p| is_go_binary(p)) {
        return Err(
            "no build output was found (sky-out/app): build the app first, or leave out \
             --no-build"
                .into(),
        );
    }
    let runtime = runtime_requires();
    let declared = declared_go_deps(root);
    let mut artefacts = Vec::new();
    let mut modules: BTreeMap<(String, String), GoModule> = BTreeMap::new();
    let mut go_versions: BTreeSet<String> = BTreeSet::new();
    let mut created_secs: Option<u64> = None;
    for p in &outputs {
        let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let r = rel(root, p);
        let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
        let kind = if is_go_binary(p) {
            ArtefactKind::Binary
        } else if ext == "wasm" {
            ArtefactKind::Wasm
        } else {
            ArtefactKind::Asset
        };
        let info = match kind {
            ArtefactKind::Binary | ArtefactKind::Wasm => {
                Some(goinfo::read_buildinfo(&bytes).map_err(|e| format!("{r}: {e}"))?)
            }
            ArtefactKind::Asset => None,
        };
        if kind == ArtefactKind::Binary && created_secs.is_none() {
            created_secs = std::fs::metadata(p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
        }
        if let Some(info) = &info {
            if !info.go_version.is_empty() {
                go_versions.insert(info.go_version.clone());
            }
            for d in &info.deps {
                let key = (d.path.clone(), d.version.clone());
                let m = modules.entry(key).or_insert_with(|| {
                    let mut origins = Vec::new();
                    if runtime.contains(&d.path) {
                        origins.push("runtime");
                    }
                    if declared
                        .iter()
                        .any(|x| *x == d.path || x.starts_with(&format!("{}/", d.path)))
                    {
                        origins.push("sky-add");
                    }
                    if origins.is_empty() {
                        origins.push("transitive");
                    }
                    let licence_dir =
                        match &d.replaced_by {
                            Some(r) if !r.version.is_empty() && r.version != "(devel)" => modcache
                                .map(|mc| crate::licences::module_dir(mc, &r.path, &r.version)),
                            // A local replacement: a directory, relative to the
                            // generated module (`sky-out/go.mod`).
                            Some(r) => Some(root.join("sky-out").join(&r.path)),
                            None => modcache
                                .map(|mc| crate::licences::module_dir(mc, &d.path, &d.version)),
                        };
                    GoModule {
                        path: d.path.clone(),
                        version: d.version.clone(),
                        sum: d.sum.clone(),
                        origins,
                        licence: licence_dir.and_then(|dir| crate::licences::detect(&dir)),
                        replaced_by: d
                            .replaced_by
                            .as_ref()
                            .map(|r| format!("{} {}", r.path, r.version).trim().to_string()),
                        linked_into: BTreeSet::new(),
                    }
                });
                m.linked_into.insert(r.clone());
            }
        }
        artefacts.push(Artefact {
            rel: r,
            sha256: crate::db_provision::sha256_hex(&bytes),
            kind,
            info,
        });
    }
    let dir_base = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_string();
    let app_name = project::sky_toml_project_key(root, "name", &dir_base);
    let app_version = project::sky_toml_project_key(root, "version", "0.0.0");
    let created = timestamp
        .clone()
        .unwrap_or_else(|| project::build_stamp::rfc3339_utc(created_secs.unwrap_or(0)));
    Ok(Inventory {
        app_name: if app_name.is_empty() {
            dir_base
        } else {
            app_name
        },
        app_version,
        sky_version: sky_version.to_string(),
        sky_commit: sky_commit.to_string(),
        go_versions: go_versions.into_iter().collect(),
        artefacts,
        modules: modules.into_values().collect(),
        sky_packages: sky_packages(root),
        postgres: pg_bundle(root),
        timestamp,
        created,
    })
}

// ── Rendering ───────────────────────────────────────────────────────────────

fn sky_purl(version: &str) -> String {
    format!("pkg:github/anzellai/sky@v{version}")
}

fn content_digest(v: &Value) -> String {
    crate::db_provision::sha256_hex(serde_json::to_string(v).unwrap_or_default().as_bytes())
}

/// A version-5-shaped UUID from a hex digest (the schema's pattern).
fn uuid_from(hex: &str) -> String {
    let h: Vec<char> = hex.chars().chain("0".repeat(32).chars()).take(32).collect();
    let s: String = h.iter().collect();
    format!(
        "{}-{}-5{}-8{}-{}",
        &s[0..8],
        &s[8..12],
        &s[13..16],
        &s[17..20],
        &s[20..32]
    )
}

fn prop(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value })
}

fn artefact_name(a: &Artefact) -> String {
    a.rel.clone()
}

/// The CycloneDX 1.6 JSON document of `inv`.
pub fn cyclonedx(inv: &Inventory) -> String {
    let app_ref = format!("app:{}", inv.app_name);
    let mut components: Vec<Value> = Vec::new();
    let mut refs: Vec<String> = Vec::new();

    let runtime_ref = "sky-runtime".to_string();
    components.push(json!({
        "type": "library",
        "bom-ref": runtime_ref,
        "name": "sky-runtime",
        "version": inv.sky_version,
        "description": "The Sky Go runtime, compiled into the app (runtime-go)",
        "purl": format!("{}#runtime-go", sky_purl(&inv.sky_version)),
        "licenses": [ { "license": { "id": crate::licences::SKY } } ],
    }));
    refs.push(runtime_ref);

    for gv in &inv.go_versions {
        let r = format!("go-stdlib:{gv}");
        components.push(json!({
            "type": "library",
            "bom-ref": r,
            "name": "std",
            "version": gv,
            "description": "The Go standard library",
            "purl": go_purl("std", gv),
            "licenses": [ { "license": { "id": crate::licences::GO_STDLIB } } ],
        }));
        refs.push(r);
    }

    for m in &inv.modules {
        let r = go_purl(&m.path, &m.version);
        let mut c = json!({
            "type": "library",
            "bom-ref": r,
            "name": m.path,
            "version": m.version,
            "purl": r,
            "scope": "required",
        });
        let mut props = vec![prop("sky:origin", &m.origins.join(","))];
        if let Some(s) = &m.sum {
            props.push(prop("sky:go.sum", s));
        }
        if let Some(rb) = &m.replaced_by {
            props.push(prop("sky:replacedBy", rb));
        }
        for a in &m.linked_into {
            props.push(prop("sky:linkedInto", a));
        }
        c["properties"] = json!(props);
        if let Some(l) = &m.licence {
            c["licenses"] = json!([ { "expression": l } ]);
        }
        components.push(c);
        refs.push(r);
    }

    for a in &inv.artefacts {
        let r = format!("file:{}", a.rel);
        let mut c = json!({
            "type": "file",
            "bom-ref": r,
            "name": artefact_name(a),
            "hashes": [ { "alg": "SHA-256", "content": a.sha256 } ],
        });
        let kind = match a.kind {
            ArtefactKind::Binary => "go-binary",
            ArtefactKind::Wasm => "wasm-client",
            ArtefactKind::Asset => "client-asset",
        };
        let mut props = vec![prop("sky:artefact", kind)];
        if let Some(i) = &a.info {
            props.push(prop("sky:goVersion", &i.go_version));
            for k in ["GOOS", "GOARCH", "CGO_ENABLED", "-trimpath"] {
                if let Some(v) = i.setting(k) {
                    props.push(prop(&format!("sky:build:{k}"), v));
                }
            }
        }
        c["properties"] = json!(props);
        components.push(c);
        refs.push(r);
    }

    if let Some(pg) = &inv.postgres {
        let r = format!("postgresql:{}", pg.version);
        let mut ext = Vec::new();
        if !pg.platform.is_empty() {
            ext.push(json!({
                "type": "bom",
                "url": format!(
                    "https://github.com/anzellai/sky/releases/download/postgres-bundle-v{}/sbom-{}.json",
                    pg.version, pg.platform
                ),
                "comment": "the SBOM of the bundle's own contents",
            }));
        }
        ext.push(json!({
            "type": "distribution",
            "url": format!(
                "https://github.com/anzellai/sky/releases/tag/postgres-bundle-v{}",
                pg.version
            ),
        }));
        components.push(json!({
            "type": "application",
            "bom-ref": r,
            "name": "postgresql",
            "version": pg.version,
            "description": "The PostgreSQL bundle embedded by `sky build --embed`",
            "licenses": [ { "license": { "id": "PostgreSQL" } } ],
            "hashes": [ { "alg": "SHA-256", "content": pg.sha256 } ],
            "externalReferences": ext,
            "properties": [ prop("sky:file", &pg.rel), prop("sky:platform", &pg.platform) ],
        }));
        refs.push(r);
    }

    for (name, version) in &inv.sky_packages {
        let r = format!("sky-package:{name}@{version}");
        components.push(json!({
            "type": "library",
            "bom-ref": r,
            "name": name,
            "version": version,
            "purl": format!("pkg:generic/{name}@{version}"),
            "properties": [ prop("sky:origin", "skydeps") ],
        }));
        refs.push(r);
    }

    components.sort_by(|a, b| a["bom-ref"].as_str().cmp(&b["bom-ref"].as_str()));
    refs.sort();

    let mut tools = vec![json!({
        "type": "application",
        "name": "sky",
        "version": inv.sky_version,
        "purl": sky_purl(&inv.sky_version),
        "externalReferences": [
            { "type": "vcs", "url": "https://github.com/anzellai/sky" },
            { "type": "distribution",
              "url": format!("https://github.com/anzellai/sky/releases/tag/v{}", inv.sky_version) },
        ],
        "properties": [
            prop("sky:commit", if inv.sky_commit.is_empty() { "release" } else { &inv.sky_commit }),
            prop("sky:provenance",
                 "release archives carry a build provenance attestation: \
                  gh attestation verify <archive> -R anzellai/sky"),
        ],
    })];
    for gv in &inv.go_versions {
        tools.push(json!({
            "type": "application",
            "name": "go",
            "version": gv,
            "purl": go_purl("go", gv),
            "description": "The Go toolchain that built the binaries",
        }));
    }

    let mut doc = json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "version": 1,
        "metadata": {
            "tools": { "components": tools },
            "component": {
                "type": "application",
                "bom-ref": app_ref,
                "name": inv.app_name,
                "version": inv.app_version,
            },
        },
        "components": components,
        "dependencies": [
            { "ref": app_ref, "dependsOn": refs },
        ],
    });
    if let Some(t) = &inv.timestamp {
        doc["metadata"]["timestamp"] = json!(t);
    }
    let serial = format!("urn:uuid:{}", uuid_from(&content_digest(&doc)));
    doc["serialNumber"] = json!(serial);
    let mut s = serde_json::to_string_pretty(&doc).unwrap_or_default();
    s.push('\n');
    s
}

fn spdx_id(prefix: &str, name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("SPDXRef-{prefix}-{clean}")
}

/// The SPDX 2.3 JSON document of `inv`.
pub fn spdx(inv: &Inventory) -> String {
    let app_id = "SPDXRef-Package-app".to_string();
    let mut packages: Vec<Value> = Vec::new();
    let mut rels: Vec<Value> = vec![json!({
        "spdxElementId": "SPDXRef-DOCUMENT",
        "relationshipType": "DESCRIBES",
        "relatedSpdxElement": app_id,
    })];
    packages.push(json!({
        "SPDXID": app_id,
        "name": inv.app_name,
        "versionInfo": inv.app_version,
        "downloadLocation": "NOASSERTION",
        "filesAnalyzed": false,
        "primaryPackagePurpose": "APPLICATION",
        "licenseConcluded": "NOASSERTION",
        "licenseDeclared": "NOASSERTION",
        "copyrightText": "NOASSERTION",
    }));
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut add =
        |mut p: Value, rel_type: &str, packages: &mut Vec<Value>, rels: &mut Vec<Value>| {
            let mut id = p["SPDXID"].as_str().unwrap_or_default().to_string();
            let mut n = 2;
            while seen.contains(&id) {
                id = format!("{}-{n}", p["SPDXID"].as_str().unwrap_or_default());
                n += 1;
            }
            seen.insert(id.clone());
            p["SPDXID"] = json!(id);
            rels.push(json!({
                "spdxElementId": app_id,
                "relationshipType": rel_type,
                "relatedSpdxElement": id,
            }));
            packages.push(p);
        };

    add(
        json!({
            "SPDXID": "SPDXRef-Package-sky-runtime",
            "name": "sky-runtime",
            "versionInfo": inv.sky_version,
            "downloadLocation": "https://github.com/anzellai/sky",
            "filesAnalyzed": false,
            "primaryPackagePurpose": "LIBRARY",
            "licenseConcluded": "NOASSERTION",
            "licenseDeclared": crate::licences::SKY,
            "copyrightText": "NOASSERTION",
            "externalRefs": [ {
                "referenceCategory": "PACKAGE-MANAGER",
                "referenceType": "purl",
                "referenceLocator": format!("{}#runtime-go", sky_purl(&inv.sky_version)),
            } ],
        }),
        "DEPENDS_ON",
        &mut packages,
        &mut rels,
    );
    for gv in &inv.go_versions {
        add(
            json!({
                "SPDXID": spdx_id("Package-go-stdlib", gv),
                "name": "std",
                "versionInfo": gv,
                "downloadLocation": "https://go.dev/dl/",
                "filesAnalyzed": false,
                "primaryPackagePurpose": "LIBRARY",
                "licenseConcluded": "NOASSERTION",
                "licenseDeclared": crate::licences::GO_STDLIB,
                "copyrightText": "NOASSERTION",
                "externalRefs": [ {
                    "referenceCategory": "PACKAGE-MANAGER",
                    "referenceType": "purl",
                    "referenceLocator": go_purl("std", gv),
                } ],
            }),
            "DEPENDS_ON",
            &mut packages,
            &mut rels,
        );
    }
    for m in &inv.modules {
        let mut p = json!({
            "SPDXID": spdx_id("Package-go", &format!("{}-{}", m.path, m.version)),
            "name": m.path,
            "versionInfo": m.version,
            "downloadLocation": format!("https://proxy.golang.org/{}/@v/{}.zip",
                crate::licences::escape_module(&m.path), crate::licences::escape_module(&m.version)),
            "filesAnalyzed": false,
            "primaryPackagePurpose": "LIBRARY",
            "licenseConcluded": "NOASSERTION",
            "licenseDeclared": m.licence.clone().unwrap_or_else(|| "NOASSERTION".into()),
            "copyrightText": "NOASSERTION",
            "externalRefs": [ {
                "referenceCategory": "PACKAGE-MANAGER",
                "referenceType": "purl",
                "referenceLocator": go_purl(&m.path, &m.version),
            } ],
            "comment": format!("origin: {}; linked into: {}{}{}",
                m.origins.join(","),
                m.linked_into.iter().cloned().collect::<Vec<_>>().join(", "),
                m.sum.as_ref().map(|s| format!("; go.sum {s}")).unwrap_or_default(),
                m.replaced_by.as_ref().map(|r| format!("; replaced by {r}")).unwrap_or_default()),
        });
        if m.replaced_by.is_some() {
            p["downloadLocation"] = json!("NOASSERTION");
        }
        add(p, "DEPENDS_ON", &mut packages, &mut rels);
    }
    for a in &inv.artefacts {
        add(
            json!({
                "SPDXID": spdx_id("File", &a.rel),
                "name": a.rel,
                "downloadLocation": "NOASSERTION",
                "filesAnalyzed": false,
                "primaryPackagePurpose": match a.kind {
                    ArtefactKind::Binary | ArtefactKind::Wasm => "APPLICATION",
                    ArtefactKind::Asset => "FILE",
                },
                "checksums": [ { "algorithm": "SHA256", "checksumValue": a.sha256 } ],
                "licenseConcluded": "NOASSERTION",
                "licenseDeclared": "NOASSERTION",
                "copyrightText": "NOASSERTION",
            }),
            "CONTAINS",
            &mut packages,
            &mut rels,
        );
    }
    if let Some(pg) = &inv.postgres {
        add(
            json!({
                "SPDXID": spdx_id("Package-postgresql", &pg.version),
                "name": "postgresql",
                "versionInfo": pg.version,
                "downloadLocation": format!(
                    "https://github.com/anzellai/sky/releases/tag/postgres-bundle-v{}", pg.version),
                "filesAnalyzed": false,
                "primaryPackagePurpose": "APPLICATION",
                "checksums": [ { "algorithm": "SHA256", "checksumValue": pg.sha256 } ],
                "licenseConcluded": "NOASSERTION",
                "licenseDeclared": "PostgreSQL",
                "copyrightText": "NOASSERTION",
                "comment": format!("embedded by `sky build --embed` as {}; the bundle's own SBOM: \
                    https://github.com/anzellai/sky/releases/download/postgres-bundle-v{}/sbom-{}.json",
                    pg.rel, pg.version, pg.platform),
            }),
            "CONTAINS",
            &mut packages,
            &mut rels,
        );
    }
    for (name, version) in &inv.sky_packages {
        add(
            json!({
                "SPDXID": spdx_id("Package-sky", &format!("{name}-{version}")),
                "name": name,
                "versionInfo": version,
                "downloadLocation": "NOASSERTION",
                "filesAnalyzed": false,
                "primaryPackagePurpose": "LIBRARY",
                "licenseConcluded": "NOASSERTION",
                "licenseDeclared": "NOASSERTION",
                "copyrightText": "NOASSERTION",
                "comment": "a .skydeps Sky package",
            }),
            "DEPENDS_ON",
            &mut packages,
            &mut rels,
        );
    }
    let mut creators = vec![format!("Tool: sky-{}", inv.sky_version)];
    for gv in &inv.go_versions {
        creators.push(format!("Tool: go-{gv}"));
    }
    let body = json!({ "packages": packages, "relationships": rels });
    let ns = format!(
        "https://sky-lang.org/spdx/{}-{}-{}",
        spdx_id("x", &inv.app_name).trim_start_matches("SPDXRef-x-"),
        inv.app_version,
        &content_digest(&body)[..16]
    );
    let doc = json!({
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": format!("{} {}", inv.app_name, inv.app_version),
        "documentNamespace": ns,
        "creationInfo": {
            "created": inv.created,
            "creators": creators,
        },
        "packages": body["packages"],
        "relationships": body["relationships"],
    });
    let mut s = serde_json::to_string_pretty(&doc).unwrap_or_default();
    s.push('\n');
    s
}

// ── Completeness ────────────────────────────────────────────────────────────

/// Every package URL an SBOM (CycloneDX or SPDX) names.
pub fn sbom_purls(doc: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(v) = serde_json::from_str::<Value>(doc) else {
        return out;
    };
    for c in v["components"].as_array().cloned().unwrap_or_default() {
        if let Some(p) = c["purl"].as_str() {
            out.insert(p.to_string());
        }
    }
    for p in v["packages"].as_array().cloned().unwrap_or_default() {
        for r in p["externalRefs"].as_array().cloned().unwrap_or_default() {
            if r["referenceType"] == "purl" {
                if let Some(l) = r["referenceLocator"].as_str() {
                    out.insert(l.to_string());
                }
            }
        }
    }
    out
}

/// The modules the build used (`(path, version)`, e.g. from `go version -m`)
/// that the SBOM does not name. Empty when the SBOM is complete.
pub fn completeness_gaps(doc: &str, used: &[(String, String)]) -> Vec<String> {
    let purls = sbom_purls(doc);
    used.iter()
        .filter(|(p, v)| !purls.contains(&go_purl(p, v)))
        .map(|(p, v)| format!("{p}@{v}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inv() -> Inventory {
        let dep = |p: &str, v: &str, o: &'static str| GoModule {
            path: p.into(),
            version: v.into(),
            sum: Some("h1:abc=".into()),
            origins: vec![o],
            licence: Some("MIT".into()),
            replaced_by: None,
            linked_into: ["sky-out/app".to_string()].into_iter().collect(),
        };
        Inventory {
            app_name: "shop".into(),
            app_version: "1.2.0".into(),
            sky_version: "0.33.3".into(),
            sky_commit: String::new(),
            go_versions: vec!["go1.27.4".into()],
            artefacts: vec![Artefact {
                rel: "sky-out/app".into(),
                sha256: "a".repeat(64),
                kind: ArtefactKind::Binary,
                info: None,
            }],
            modules: vec![
                dep("github.com/google/uuid", "v1.6.0", "runtime"),
                dep("github.com/foo/bar", "v0.0.0-2024+incompatible", "sky-add"),
            ],
            sky_packages: vec![("acme/ui".into(), "0.1.0".into())],
            postgres: Some(PgBundle {
                rel: "sky-out/postgres-bundle.tar.gz".into(),
                version: "18.6".into(),
                platform: "darwin-arm64".into(),
                sha256: "b".repeat(64),
            }),
            timestamp: None,
            created: "2026-12-10T00:00:00Z".into(),
        }
    }

    fn used() -> Vec<(String, String)> {
        vec![
            ("github.com/google/uuid".into(), "v1.6.0".into()),
            (
                "github.com/foo/bar".into(),
                "v0.0.0-2024+incompatible".into(),
            ),
        ]
    }

    #[test]
    fn both_formats_name_every_module_the_build_used() {
        let i = inv();
        assert!(completeness_gaps(&cyclonedx(&i), &used()).is_empty());
        assert!(completeness_gaps(&spdx(&i), &used()).is_empty());
    }

    /// The falsifier: a generator that leaves one module out fails the
    /// completeness check, in both formats, naming the module.
    #[test]
    fn a_module_left_out_of_the_generator_fails_completeness() {
        let mut i = inv();
        i.modules.retain(|m| m.path != "github.com/google/uuid");
        for doc in [cyclonedx(&i), spdx(&i)] {
            assert_eq!(
                completeness_gaps(&doc, &used()),
                vec!["github.com/google/uuid@v1.6.0".to_string()]
            );
        }
    }

    #[test]
    fn output_is_deterministic_and_has_no_time_unless_asked() {
        let i = inv();
        assert_eq!(cyclonedx(&i), cyclonedx(&i));
        assert_eq!(spdx(&i), spdx(&i));
        assert!(!cyclonedx(&i).contains("timestamp"));
        let mut t = inv();
        t.timestamp = Some("2026-12-10T10:00:00Z".into());
        assert!(cyclonedx(&t).contains("\"timestamp\": \"2026-12-10T10:00:00Z\""));
        // The serial number follows the content.
        assert_ne!(cyclonedx(&i), cyclonedx(&t));
    }

    #[test]
    fn purl_encodes_a_plus_in_the_version() {
        assert_eq!(
            go_purl("github.com/foo/bar", "v2.0.0+incompatible"),
            "pkg:golang/github.com/foo/bar@v2.0.0%2Bincompatible"
        );
    }

    #[test]
    fn go_mod_requires_reads_blocks_and_single_lines() {
        let src = "module sky-app\n\nrequire github.com/a/b v1.0.0\nrequire (\n\tgithub.com/c/d v1.0.0 // indirect\n\tgolang.org/x/sys v0.1.0\n)\n";
        let r = go_mod_requires(src);
        assert!(
            r.contains("github.com/a/b")
                && r.contains("github.com/c/d")
                && r.contains("golang.org/x/sys")
        );
        assert_eq!(r.len(), 3);
    }

    /// A Sky.Spa build: the backend binary, the wasm client and its assets
    /// are each listed with their SHA-256, the client's own modules are
    /// listed, and the `.br` / `.gz` copies are not separate files.
    #[test]
    fn a_spa_build_lists_the_wasm_client_and_its_assets() {
        let root = std::env::temp_dir().join(format!("sky-sbom-spa-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let be = root.join(".split/backend/sky-out");
        let dist = root.join(".split/frontend/dist");
        std::fs::create_dir_all(&be).unwrap();
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(root.join("sky.toml"), "name = \"spa\"\nversion = \"0.2.0\"\n\n[\"go.dependencies\"]\n\"github.com/acme/kit\" = \"v1.0.0\"\n").unwrap();
        std::fs::write(be.join("go.mod"), "module sky-app\n").unwrap();
        let backend = "path\tsky-app\nmod\tsky-app\t(devel)\t\ndep\tgithub.com/google/uuid\tv1.6.0\th1:x=\ndep\tgithub.com/acme/kit\tv1.0.0\th1:y=\n";
        let client = "path\tsky-app\nmod\tsky-app\t(devel)\t\ndep\tgithub.com/rivo/uniseg\tv0.4.7\th1:z=\nbuild\tGOOS=js\nbuild\tGOARCH=wasm\n";
        std::fs::write(
            be.join("app"),
            crate::goinfo::tests::fake_binary("go1.27.4", backend),
        )
        .unwrap();
        std::fs::write(
            dist.join("main.abc123.wasm"),
            crate::goinfo::tests::fake_binary("go1.27.4", client),
        )
        .unwrap();
        std::fs::write(dist.join("main.abc123.wasm.br"), b"compressed").unwrap();
        std::fs::write(dist.join("wasm_exec.js"), b"// js").unwrap();
        let inv = collect(&root, "0.33.3", "", None, None).expect("inventory");
        let rels: Vec<&str> = inv.artefacts.iter().map(|a| a.rel.as_str()).collect();
        assert_eq!(
            rels,
            vec![
                ".split/backend/sky-out/app",
                ".split/frontend/dist/main.abc123.wasm",
                ".split/frontend/dist/wasm_exec.js",
            ]
        );
        assert_eq!(inv.artefacts[1].kind, ArtefactKind::Wasm);
        let m = |p: &str| inv.modules.iter().find(|m| m.path == p).unwrap().clone();
        assert_eq!(m("github.com/acme/kit").origins, vec!["sky-add"]);
        assert_eq!(m("github.com/google/uuid").origins, vec!["runtime"]);
        assert!(m("github.com/rivo/uniseg")
            .linked_into
            .contains(".split/frontend/dist/main.abc123.wasm"));
        let doc = cyclonedx(&inv);
        assert!(doc.contains("\"wasm-client\""), "{doc}");
        assert!(
            doc.contains(&crate::db_provision::sha256_hex(b"// js")),
            "{doc}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_embedded_runtime_requires_its_modules() {
        let r = runtime_requires();
        assert!(r.contains("github.com/google/uuid"), "{r:?}");
    }
}
