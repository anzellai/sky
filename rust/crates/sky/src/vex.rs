//! `sky audit --vex <file>` (#400): the audit's findings as VEX statements,
//! in OpenVEX 0.2.0 (default) or CycloneDX 1.6 VEX (`--format cyclonedx`).
//!
//! A scanner that reads an SBOM lists every advisory of every module. A VEX
//! statement says, per advisory, whether it affects this app:
//!
//! | What the audit knows | Status | CycloneDX state |
//! |---|---|---|
//! | govulncheck found a call path to a vulnerable symbol | `affected` | `exploitable` |
//! | govulncheck found the module or package, no call path | `not_affected`, `vulnerable_code_not_in_execute_path` | `not_affected`, `code_not_reachable` |
//! | only osv-scanner reported it (no call analysis) | `under_investigation` | `in_triage` |
//! | an `--ignore` names it and no scanner reports it for this build | `fixed` | `resolved` |
//!
//! The rules that keep a statement honest:
//!
//! * One advisory (with its aliases) gets one statement over every module
//!   the audit checked. If ANY of them reaches it, the statement is
//!   `affected`: a reachable advisory is never `not_affected`, whatever
//!   another module says and whatever an `--ignore` says.
//! * An `--ignore` never changes a status. Its date and reason go into the
//!   statement (`action_statement` / `impact_statement` / `status_notes`).
//! * An ignore that matches no finding is `fixed` only when the audit checked
//!   every module. When something was not checked it is `under_investigation`.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::audit::{Fact, Ignore, Reach};

/// An OpenVEX status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Affected,
    NotAffected,
    Fixed,
    UnderInvestigation,
}

impl Status {
    pub fn openvex(self) -> &'static str {
        match self {
            Status::Affected => "affected",
            Status::NotAffected => "not_affected",
            Status::Fixed => "fixed",
            Status::UnderInvestigation => "under_investigation",
        }
    }
    pub fn cyclonedx(self) -> &'static str {
        match self {
            Status::Affected => "exploitable",
            Status::NotAffected => "not_affected",
            Status::Fixed => "resolved",
            Status::UnderInvestigation => "in_triage",
        }
    }
}

/// One VEX statement: one advisory, the modules it was found in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// The advisory id (a GO- id first when there is one).
    pub id: String,
    pub aliases: Vec<String>,
    /// `(module, version)`; `stdlib` for the standard library.
    pub subcomponents: Vec<(String, String)>,
    pub status: Status,
    pub justification: Option<&'static str>,
    pub impact: Option<String>,
    pub action: Option<String>,
    pub notes: Option<String>,
    pub summary: String,
}

/// A package URL for a module the audit reports.
pub fn purl(module: &str, version: &str) -> String {
    if module == "stdlib" {
        crate::sbom::go_purl("std", version)
    } else {
        crate::sbom::go_purl(module, version)
    }
}

/// Group the facts by advisory (aliases merge) and give each group a status.
/// `checked_everything` is false when the audit could not check a module.
pub fn statements(
    facts: &[Fact],
    ignores: &[Ignore],
    today: &str,
    checked_everything: bool,
) -> Vec<Statement> {
    // Merge facts that share any id.
    let mut groups: Vec<(BTreeSet<String>, Vec<&Fact>)> = Vec::new();
    for f in facts {
        let ids: BTreeSet<String> = f.ids.iter().cloned().collect();
        let hits: Vec<usize> = groups
            .iter()
            .enumerate()
            .filter(|(_, (g, _))| !g.is_disjoint(&ids))
            .map(|(i, _)| i)
            .collect();
        let mut merged = (ids, vec![f]);
        for &i in hits.iter().rev() {
            let (g, fs) = groups.remove(i);
            merged.0.extend(g);
            merged.1.extend(fs);
        }
        groups.push(merged);
    }
    let ignore_text = |i: &Ignore| {
        if i.until.as_str() >= today {
            format!("set aside with --ignore until {}: {}", i.until, i.reason)
        } else {
            format!(
                "an --ignore set it aside until {} ({}); that date has passed",
                i.until, i.reason
            )
        }
    };
    let mut out = Vec::new();
    for (ids, fs) in &groups {
        let mut sorted: Vec<String> = ids.iter().cloned().collect();
        sorted.sort_by_key(|i| (!i.starts_with("GO-"), i.clone()));
        let id = sorted[0].clone();
        let aliases = sorted[1..].to_vec();
        let mut subs: Vec<(String, String)> = fs
            .iter()
            .map(|f| (f.module.clone(), f.version.clone()))
            .collect();
        subs.sort();
        subs.dedup();
        // The strongest reach wins: Called < NotCalled < Unknown in the
        // enum's order, so the minimum is the most reached.
        let reach = fs.iter().map(|f| f.reach).min().unwrap_or(Reach::Unknown);
        let ignore = ignores.iter().find(|i| ids.contains(&i.id));
        let summary = fs
            .iter()
            .map(|f| f.summary.as_str())
            .find(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string();
        let fixed: Vec<String> = fs
            .iter()
            .filter_map(|f| {
                f.fixed.as_ref().map(|x| {
                    format!(
                        "{} {}",
                        if f.module == "stdlib" {
                            "Go"
                        } else {
                            &f.module
                        },
                        x
                    )
                })
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut st = Statement {
            id,
            aliases,
            subcomponents: subs,
            status: Status::UnderInvestigation,
            justification: None,
            impact: None,
            action: None,
            notes: None,
            summary,
        };
        match reach {
            Reach::Called => {
                st.status = Status::Affected;
                let symbols: BTreeSet<&str> =
                    fs.iter().filter_map(|f| f.symbol.as_deref()).collect();
                let fix = if fixed.is_empty() {
                    "no fixed version yet: remove or replace the dependency".to_string()
                } else {
                    format!("update to {}", fixed.join(", "))
                };
                st.action = Some(match ignore {
                    Some(i) => format!("{fix}; {}", ignore_text(i)),
                    None => fix,
                });
                st.notes = Some(format!(
                    "govulncheck {} found a call path to {}",
                    crate::audit::GOVULNCHECK_VERSION,
                    symbols.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
            Reach::NotCalled => {
                st.status = Status::NotAffected;
                st.justification = Some("vulnerable_code_not_in_execute_path");
                let base = format!(
                    "govulncheck {} found no call path from the app to the vulnerable code",
                    crate::audit::GOVULNCHECK_VERSION
                );
                st.impact = Some(match ignore {
                    Some(i) => format!("{base}; {}", ignore_text(i)),
                    None => base,
                });
            }
            Reach::Unknown => {
                st.status = Status::UnderInvestigation;
                let base = format!(
                    "osv-scanner {} reports the module version; no call analysis covers it",
                    crate::audit::OSV_VERSION
                );
                st.notes = Some(match ignore {
                    Some(i) => format!("{base}; {}", ignore_text(i)),
                    None => base,
                });
            }
        }
        out.push(st);
    }
    // Ignores that match no finding.
    for i in ignores {
        if groups.iter().any(|(ids, _)| ids.contains(&i.id)) {
            continue;
        }
        let (status, notes) = if checked_everything {
            (
                Status::Fixed,
                format!("no scanner reports it for this build; {}", ignore_text(i)),
            )
        } else {
            (
                Status::UnderInvestigation,
                format!(
                    "the audit could not check every module, so it is not known whether this \
                     build is affected; {}",
                    ignore_text(i)
                ),
            )
        };
        out.push(Statement {
            id: i.id.clone(),
            aliases: Vec::new(),
            subcomponents: Vec::new(),
            status,
            justification: None,
            impact: None,
            action: None,
            notes: Some(notes),
            summary: String::new(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The product the statements are about: the app.
pub struct Product {
    pub name: String,
    pub version: String,
}

impl Product {
    pub fn id(&self) -> String {
        format!("pkg:generic/{}@{}", self.name, self.version)
    }
}

fn tooling(sky_version: &str) -> String {
    format!(
        "sky v{sky_version} audit (govulncheck {}, osv-scanner {})",
        crate::audit::GOVULNCHECK_VERSION,
        crate::audit::OSV_VERSION
    )
}

/// The OpenVEX 0.2.0 document.
pub fn openvex(st: &[Statement], product: &Product, sky_version: &str, timestamp: &str) -> String {
    let statements: Vec<Value> = st
        .iter()
        .map(|s| {
            let mut v = json!({
                "vulnerability": { "name": s.id },
                "products": [ {
                    "@id": product.id(),
                } ],
                "status": s.status.openvex(),
            });
            if !s.aliases.is_empty() {
                v["vulnerability"]["aliases"] = json!(s.aliases);
            }
            if !s.summary.is_empty() {
                v["vulnerability"]["description"] = json!(s.summary);
            }
            if !s.subcomponents.is_empty() {
                v["products"][0]["subcomponents"] = json!(s
                    .subcomponents
                    .iter()
                    .map(|(m, ver)| json!({ "@id": purl(m, ver) }))
                    .collect::<Vec<_>>());
            }
            if let Some(j) = s.justification {
                v["justification"] = json!(j);
            }
            if let Some(i) = &s.impact {
                v["impact_statement"] = json!(i);
            }
            if let Some(a) = &s.action {
                v["action_statement"] = json!(a);
            }
            if let Some(n) = &s.notes {
                v["status_notes"] = json!(n);
            }
            v
        })
        .collect();
    let body = json!({ "statements": statements });
    let digest = crate::db_provision::sha256_hex(
        format!(
            "{}{}",
            serde_json::to_string(&body).unwrap_or_default(),
            timestamp
        )
        .as_bytes(),
    );
    let doc = json!({
        "@context": "https://openvex.dev/ns/v0.2.0",
        "@id": format!("https://sky-lang.org/vex/{}/{}", product.name, &digest[..16]),
        "author": "sky audit",
        "role": "Document Creator",
        "timestamp": timestamp,
        "version": 1,
        "tooling": tooling(sky_version),
        "statements": body["statements"],
    });
    let mut s = serde_json::to_string_pretty(&doc).unwrap_or_default();
    s.push('\n');
    s
}

/// The CycloneDX 1.6 VEX document (a BOM with `vulnerabilities`).
pub fn cyclonedx(
    st: &[Statement],
    product: &Product,
    sky_version: &str,
    timestamp: &str,
) -> String {
    let mut comps: BTreeSet<(String, String)> = BTreeSet::new();
    for s in st {
        for c in &s.subcomponents {
            comps.insert(c.clone());
        }
    }
    let components: Vec<Value> = comps
        .iter()
        .map(|(m, v)| {
            json!({
                "type": "library",
                "bom-ref": purl(m, v),
                "name": if m == "stdlib" { "std" } else { m.as_str() },
                "version": v,
                "purl": purl(m, v),
            })
        })
        .collect();
    let app_ref = product.id();
    let vulns: Vec<Value> = st
        .iter()
        .map(|s| {
            let source_url = if s.id.starts_with("GO-") {
                format!("https://pkg.go.dev/vuln/{}", s.id)
            } else {
                format!("https://osv.dev/vulnerability/{}", s.id)
            };
            let mut analysis = json!({ "state": s.status.cyclonedx() });
            if s.justification.is_some() {
                analysis["justification"] = json!("code_not_reachable");
            }
            let detail: Vec<&str> = [&s.impact, &s.action, &s.notes]
                .iter()
                .filter_map(|x| x.as_deref())
                .collect();
            if !detail.is_empty() {
                analysis["detail"] = json!(detail.join("; "));
            }
            if s.status == Status::Affected {
                analysis["response"] = json!(["update"]);
            }
            let affects: Vec<Value> = if s.subcomponents.is_empty() {
                vec![json!({ "ref": app_ref })]
            } else {
                s.subcomponents
                    .iter()
                    .map(|(m, v)| json!({ "ref": purl(m, v) }))
                    .collect()
            };
            let mut v = json!({
                "bom-ref": format!("vex:{}", s.id),
                "id": s.id,
                "source": { "name": "OSV", "url": source_url },
                "analysis": analysis,
                "affects": affects,
            });
            if !s.summary.is_empty() {
                v["description"] = json!(s.summary);
            }
            if !s.aliases.is_empty() {
                v["references"] = json!(s
                    .aliases
                    .iter()
                    .map(|a| json!({ "id": a, "source": { "name": "OSV",
                        "url": format!("https://osv.dev/vulnerability/{a}") } }))
                    .collect::<Vec<_>>());
            }
            v
        })
        .collect();
    let mut doc = json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": { "components": [ {
                "type": "application",
                "name": "sky",
                "version": sky_version,
                "description": tooling(sky_version),
            } ] },
            "component": {
                "type": "application",
                "bom-ref": app_ref,
                "name": product.name,
                "version": product.version,
            },
        },
        "components": components,
        "vulnerabilities": vulns,
    });
    let digest =
        crate::db_provision::sha256_hex(serde_json::to_string(&doc).unwrap_or_default().as_bytes());
    let h = &digest;
    doc["serialNumber"] = json!(format!(
        "urn:uuid:{}-{}-5{}-8{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    ));
    let mut s = serde_json::to_string_pretty(&doc).unwrap_or_default();
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(ids: &[&str], module: &str, reach: Reach) -> Fact {
        Fact {
            ids: ids.iter().map(|s| s.to_string()).collect(),
            module: module.into(),
            version: "v1.0.0".into(),
            fixed: Some("v1.0.1".into()),
            summary: "a bug".into(),
            reach,
            symbol: (reach == Reach::Called).then(|| "Parse".into()),
        }
    }

    fn ignore(id: &str, until: &str) -> Ignore {
        Ignore {
            id: id.into(),
            until: until.into(),
            reason: "upstream has no fix".into(),
        }
    }

    const TODAY: &str = "2026-12-10";

    #[test]
    fn each_status_comes_from_what_the_audit_knows() {
        let facts = vec![
            fact(&["GO-1"], "a.example/m", Reach::Called),
            fact(&["GO-2"], "b.example/m", Reach::NotCalled),
            fact(&["GHSA-3"], "c.example/m", Reach::Unknown),
        ];
        let st = statements(&facts, &[ignore("GO-9", "2027-01-01")], TODAY, true);
        let by = |id: &str| st.iter().find(|s| s.id == id).unwrap().clone();
        assert_eq!(by("GO-1").status, Status::Affected);
        assert!(by("GO-1")
            .action
            .unwrap()
            .contains("update to a.example/m v1.0.1"));
        assert_eq!(by("GO-2").status, Status::NotAffected);
        assert_eq!(
            by("GO-2").justification,
            Some("vulnerable_code_not_in_execute_path")
        );
        assert_eq!(by("GHSA-3").status, Status::UnderInvestigation);
        // An ignore whose advisory no scanner reports: fixed, with its reason.
        let g9 = by("GO-9");
        assert_eq!(g9.status, Status::Fixed);
        assert!(g9.notes.unwrap().contains("upstream has no fix"));
    }

    /// Validate `doc` against a published schema (tests/fixtures/schemas).
    fn validate(doc: &str, id: &str) -> Result<(), String> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/schemas");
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
            (
                "https://github.com/openvex/spec/openvex_json_schema_0.2.0.json",
                "openvex_json_schema.json",
            ),
        ] {
            c.add_resource(url, load(file)).unwrap();
        }
        let idx = c.compile(id, &mut schemas).unwrap();
        let v: serde_json::Value = serde_json::from_str(doc).unwrap();
        schemas
            .validate(&v, idx)
            .map_err(|e| format!("{id}: {e:#}\n{doc}"))
    }

    /// Both formats, with one statement of each status, validate against the
    /// OpenVEX 0.2.0 and CycloneDX 1.6 schemas.
    #[test]
    fn every_status_validates_in_both_formats() {
        let facts = vec![
            fact(&["GO-1"], "a.example/m", Reach::Called),
            fact(&["GO-2", "GHSA-2"], "b.example/m", Reach::NotCalled),
            fact(&["GHSA-3"], "c.example/m", Reach::Unknown),
            Fact {
                ids: vec!["GO-4".into()],
                module: "stdlib".into(),
                version: "go1.27.3".into(),
                fixed: Some("go1.27.4".into()),
                summary: "net/http".into(),
                reach: Reach::Called,
                symbol: Some("http.Serve".into()),
            },
        ];
        let st = statements(&facts, &[ignore("GO-9", "2027-01-01")], TODAY, true);
        let statuses: Vec<Status> = st.iter().map(|s| s.status).collect();
        for want in [
            Status::Affected,
            Status::NotAffected,
            Status::Fixed,
            Status::UnderInvestigation,
        ] {
            assert!(statuses.contains(&want), "{want:?} in {statuses:?}");
        }
        let p = Product {
            name: "shop".into(),
            version: "1.0.0".into(),
        };
        let ov = openvex(&st, &p, "0.33.3", "2026-12-10T00:00:00Z");
        let ovx = "https://github.com/openvex/spec/openvex_json_schema_0.2.0.json";
        validate(&ov, ovx).unwrap();
        // The validator has teeth: a status OpenVEX does not define fails.
        assert!(validate(&ov.replace("\"under_investigation\"", "\"unknown\""), ovx).is_err());
        assert!(ov.contains("pkg:golang/std@go1.27.3"), "{ov}");
        let cdx = cyclonedx(&st, &p, "0.33.3", "2026-12-10T00:00:00Z");
        let bom = "http://cyclonedx.org/schema/bom-1.6.schema.json";
        validate(&cdx, bom).unwrap();
        assert!(validate(&cdx.replace("\"in_triage\"", "\"maybe\""), bom).is_err());
        for s in [
            "exploitable",
            "not_affected",
            "resolved",
            "in_triage",
            "code_not_reachable",
        ] {
            assert!(cdx.contains(s), "{s}: {cdx}");
        }
    }

    #[test]
    fn an_unmatched_ignore_is_not_fixed_when_something_was_not_checked() {
        let st = statements(&[], &[ignore("GO-9", "2027-01-01")], TODAY, false);
        assert_eq!(st[0].status, Status::UnderInvestigation);
    }

    /// The falsifier: an advisory the app reaches is never `not_affected`,
    /// whatever another module, an alias group or an ignore says.
    #[test]
    fn a_reachable_advisory_is_never_not_affected() {
        let cases: Vec<Vec<Fact>> = vec![
            // Reached in the backend, not called in the wasm client.
            vec![
                fact(&["GO-1"], "a.example/m", Reach::NotCalled),
                fact(&["GO-1"], "a.example/m", Reach::Called),
            ],
            // osv-scanner's alias group and govulncheck's call path merge.
            vec![
                fact(&["GO-1", "GHSA-x"], "a.example/m", Reach::Unknown),
                fact(&["GO-1"], "a.example/m", Reach::Called),
            ],
            vec![
                fact(&["GHSA-x"], "a.example/m", Reach::Unknown),
                fact(&["GO-1", "GHSA-x"], "a.example/m", Reach::NotCalled),
                fact(&["GO-1"], "a.example/m", Reach::Called),
            ],
        ];
        for facts in cases {
            for ign in [
                vec![],
                vec![ignore("GO-1", "2027-01-01")],
                vec![ignore("GHSA-x", "2027-01-01")],
            ] {
                let st = statements(&facts, &ign, TODAY, true);
                let go1 = st
                    .iter()
                    .find(|s| s.id == "GO-1")
                    .expect("GO-1 has a statement");
                assert_eq!(go1.status, Status::Affected, "{facts:?} {ign:?}");
                assert!(go1.justification.is_none());
                // No other statement speaks for the reached module.
                assert!(
                    st.iter()
                        .all(|s| s.id == "GO-1" || s.subcomponents.is_empty()),
                    "{st:?}"
                );
                for doc in [
                    openvex(
                        &st,
                        &Product {
                            name: "app".into(),
                            version: "1".into(),
                        },
                        "0.33.3",
                        "2026-12-10T00:00:00Z",
                    ),
                    cyclonedx(
                        &st,
                        &Product {
                            name: "app".into(),
                            version: "1".into(),
                        },
                        "0.33.3",
                        "2026-12-10T00:00:00Z",
                    ),
                ] {
                    assert!(!doc.contains("not_affected"), "{doc}");
                }
            }
        }
    }

    #[test]
    fn an_ignore_reason_reaches_the_statement_and_does_not_change_its_status() {
        let facts = vec![fact(&["GO-2"], "b.example/m", Reach::NotCalled)];
        let st = statements(&facts, &[ignore("GO-2", "2027-01-01")], TODAY, true);
        assert_eq!(st[0].status, Status::NotAffected);
        assert!(st[0]
            .impact
            .as_ref()
            .unwrap()
            .contains("until 2027-01-01: upstream has no fix"));
        let st = statements(&facts, &[ignore("GO-2", "2026-01-01")], TODAY, true);
        assert!(st[0]
            .impact
            .as_ref()
            .unwrap()
            .contains("that date has passed"));
    }
}
