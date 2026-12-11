//! Licences of the Go modules an app links (#399, #400).
//!
//! A Go module declares its licence with a licence file at its root
//! (`LICENSE`, `LICENCE`, `COPYING`, with any suffix). `go.mod` has no
//! licence field. This module reads those files from the Go module cache and
//! names the licence by the SPDX identifier whose text it holds. A module with
//! no licence file, or with a text this module does not know, has no
//! licence: the SBOM writes `NOASSERTION` for it and the licence policy of
//! `sky audit --licences` refuses it unless the policy allows it.
//!
//! The classifier matches the fixed sentences of each licence text. It never
//! guesses from a file name.

use std::path::{Path, PathBuf};

/// The SPDX identifier of one licence text, or `None` when the text is not a
/// licence this classifier knows.
pub fn classify(text: &str) -> Option<&'static str> {
    // Fold whitespace, so line wrapping does not change the result.
    let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let has = |s: &str| t.contains(s);
    let lower = t.to_ascii_lowercase();
    if has("GNU AFFERO GENERAL PUBLIC LICENSE") {
        return Some("AGPL-3.0-only");
    }
    if has("GNU LESSER GENERAL PUBLIC LICENSE") {
        return Some(if has("Version 2.1") {
            "LGPL-2.1-only"
        } else {
            "LGPL-3.0-only"
        });
    }
    if has("GNU GENERAL PUBLIC LICENSE") {
        return Some(if has("Version 2,") || has("Version 2 ") {
            "GPL-2.0-only"
        } else {
            "GPL-3.0-only"
        });
    }
    if has("Server Side Public License") {
        return Some("SSPL-1.0");
    }
    if has("Mozilla Public License Version 2.0") || has("Mozilla Public License, version 2.0") {
        return Some("MPL-2.0");
    }
    if has("Apache License") && has("Version 2.0") {
        return Some("Apache-2.0");
    }
    if has("Permission is hereby granted, free of charge, to any person obtaining a copy") {
        return Some("MIT");
    }
    if has("Redistribution and use in source and binary forms") {
        // The third clause (no endorsement) makes it BSD-3-Clause.
        return Some(
            if lower.contains("neither the name") || lower.contains("may not be used to endorse") {
                "BSD-3-Clause"
            } else {
                "BSD-2-Clause"
            },
        );
    }
    if has("Permission to use, copy, modify, and/or distribute this software for any purpose")
        || has("Permission to use, copy, modify, and distribute this software for any purpose")
    {
        return Some("ISC");
    }
    if has("This is free and unencumbered software released into the public domain") {
        return Some("Unlicense");
    }
    if has("CC0 1.0 Universal") {
        return Some("CC0-1.0");
    }
    if has("This software is provided 'as-is', without any express or implied warranty")
        && has("Permission is granted to anyone to use this software for any purpose")
    {
        return Some("Zlib");
    }
    None
}

/// The licence files at the root of `dir`, sorted by name.
fn licence_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_uppercase();
            n.starts_with("LICENSE") || n.starts_with("LICENCE") || n.starts_with("COPYING")
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// The SPDX expression of the licence files at the root of `dir`: one id, or
/// several joined with ` AND ` (each file holds a licence the code is under).
/// `None` when there is no licence file or no file holds a known text.
pub fn detect(dir: &Path) -> Option<String> {
    let mut ids: Vec<&'static str> = Vec::new();
    for f in licence_files(dir) {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        if let Some(id) = classify(&text) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    if ids.is_empty() {
        return None;
    }
    ids.sort_unstable();
    Some(ids.join(" AND "))
}

/// A module path or version as the module cache writes it: each upper-case
/// letter becomes `!` and its lower-case form.
pub fn escape_module(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('!');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The module cache directory of `path@version`.
pub fn module_dir(modcache: &Path, path: &str, version: &str) -> PathBuf {
    modcache.join(format!(
        "{}@{}",
        escape_module(path),
        escape_module(version)
    ))
}

/// `go env GOMODCACHE`, or `None` when `go` does not answer.
pub fn go_modcache() -> Option<PathBuf> {
    let o = std::process::Command::new("go")
        .args(["env", "GOMODCACHE"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// The licence the Go standard library and toolchain are under.
pub const GO_STDLIB: &str = "BSD-3-Clause";
/// The licence Sky (the compiler and its runtime) is under (`LICENSE`).
pub const SKY: &str = "Apache-2.0";

// ── The licence policy of `sky audit --licences` (#400) ─────────────────────

/// The licences the default policy allows: permissive ones, and MPL-2.0
/// (file-level copyleft; the Sky runtime links a MPL-2.0 module).
pub const DEFAULT_ALLOW: &[&str] = &[
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "CC0-1.0",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "PostgreSQL",
    "Unlicense",
    "Zlib",
];

/// The licences the default policy refuses: strong copyleft and
/// source-available licences.
pub const DEFAULT_DENY: &[&str] = &[
    "AGPL-3.0-only",
    "AGPL-3.0-or-later",
    "GPL-2.0-only",
    "GPL-2.0-or-later",
    "GPL-3.0-only",
    "GPL-3.0-or-later",
    "LGPL-2.1-only",
    "LGPL-3.0-only",
    "SSPL-1.0",
];

/// What the policy says about one module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// A licence on the deny list.
    Denied(String),
    /// A licence on neither list: refused until a person classifies it.
    NotAllowed(String),
    /// No licence was found, and the policy does not allow that.
    Unknown,
}

/// An allow list, a deny list, and the modules allowed with no licence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// Every module may have no licence (`unknown = true`).
    pub unknown_all: bool,
    /// These module paths may have no licence (`unknown = [ … ]`).
    pub unknown_modules: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            allow: DEFAULT_ALLOW.iter().map(|s| s.to_string()).collect(),
            deny: DEFAULT_DENY.iter().map(|s| s.to_string()).collect(),
            unknown_all: false,
            unknown_modules: Vec::new(),
        }
    }
}

impl Policy {
    /// The `[licences]` table of a policy file over the default policy.
    pub fn from_tables(t: &crate::policy::Tables) -> Result<Policy, String> {
        use crate::policy::{check_keys, get, Value};
        check_keys(t, "licences", &["allow", "deny", "unknown"])?;
        let mut p = Policy::default();
        let list = |k: &str| -> Result<Option<Vec<String>>, String> {
            match get(t, "licences", k) {
                None => Ok(None),
                Some(Value::List(v)) => Ok(Some(v.clone())),
                Some(_) => Err(format!("[licences] {k} must be a list of strings")),
            }
        };
        if let Some(a) = list("allow")? {
            p.allow = a;
        }
        if let Some(d) = list("deny")? {
            p.deny = d;
        }
        match get(t, "licences", "unknown") {
            None => {}
            Some(Value::Bool(b)) => p.unknown_all = *b,
            Some(Value::List(v)) => p.unknown_modules = v.clone(),
            Some(_) => {
                return Err(
                    "[licences] unknown must be true/false or a list of module paths".into(),
                )
            }
        }
        Ok(p)
    }

    /// Judge `module` with licence expression `licence` (`None`: none found).
    /// `A AND B` needs both allowed; `A OR B` needs one alternative allowed.
    /// A denied id refuses its alternative.
    pub fn judge(&self, module: &str, licence: Option<&str>) -> Verdict {
        let Some(expr) = licence else {
            return if self.unknown_all || self.unknown_modules.iter().any(|m| m == module) {
                Verdict::Allowed
            } else {
                Verdict::Unknown
            };
        };
        let mut first_refusal: Option<Verdict> = None;
        for alt in expr.split(" OR ") {
            let ids: Vec<&str> = alt
                .split(" AND ")
                .map(|s| s.trim().trim_matches(|c| c == '(' || c == ')'))
                .collect();
            if let Some(d) = ids.iter().find(|i| self.deny.iter().any(|x| x == *i)) {
                first_refusal.get_or_insert(Verdict::Denied(d.to_string()));
                continue;
            }
            if let Some(n) = ids.iter().find(|i| !self.allow.iter().any(|x| x == *i)) {
                first_refusal.get_or_insert(Verdict::NotAllowed(n.to_string()));
                continue;
            }
            return Verdict::Allowed;
        }
        first_refusal.unwrap_or(Verdict::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_allows_denies_and_refuses_the_unknown() {
        let p = Policy::default();
        assert_eq!(p.judge("a", Some("MIT")), Verdict::Allowed);
        assert_eq!(p.judge("a", Some("Apache-2.0 AND MIT")), Verdict::Allowed);
        assert_eq!(
            p.judge("a", Some("GPL-3.0-only")),
            Verdict::Denied("GPL-3.0-only".into())
        );
        assert_eq!(
            p.judge("a", Some("MIT AND AGPL-3.0-only")),
            Verdict::Denied("AGPL-3.0-only".into())
        );
        assert_eq!(p.judge("a", Some("GPL-3.0-only OR MIT")), Verdict::Allowed);
        assert_eq!(
            p.judge("a", Some("EUPL-1.2")),
            Verdict::NotAllowed("EUPL-1.2".into())
        );
        // A module with no licence is refused unless the policy allows it.
        assert_eq!(p.judge("example.com/x", None), Verdict::Unknown);
        let t = crate::policy::parse("[licences]\nunknown = [\"example.com/x\"]\n").unwrap();
        let q = Policy::from_tables(&t).unwrap();
        assert_eq!(q.judge("example.com/x", None), Verdict::Allowed);
        assert_eq!(q.judge("example.com/y", None), Verdict::Unknown);
        let t = crate::policy::parse("[licences]\nunknown = true\nallow = [\"MIT\"]\ndeny = []\n")
            .unwrap();
        let r = Policy::from_tables(&t).unwrap();
        assert_eq!(r.judge("example.com/y", None), Verdict::Allowed);
        assert_eq!(
            r.judge("a", Some("Apache-2.0")),
            Verdict::NotAllowed("Apache-2.0".into())
        );
        let t = crate::policy::parse("[licences]\nallow = \"MIT\"\n").unwrap();
        assert!(Policy::from_tables(&t).is_err());
    }

    #[test]
    fn known_texts_are_named() {
        assert_eq!(
            classify("Permission is hereby granted, free of charge, to any person obtaining a copy\nof this software"),
            Some("MIT")
        );
        assert_eq!(
            classify("                                 Apache License\n                           Version 2.0, January 2004"),
            Some("Apache-2.0")
        );
        let bsd = "Redistribution and use in source and binary forms, with or without\nmodification, are permitted";
        assert_eq!(classify(bsd), Some("BSD-2-Clause"));
        assert_eq!(
            classify(&format!(
                "{bsd}\n * Neither the name of Google Inc. nor the names"
            )),
            Some("BSD-3-Clause")
        );
        assert_eq!(
            classify("GNU AFFERO GENERAL PUBLIC LICENSE Version 3"),
            Some("AGPL-3.0-only")
        );
        assert_eq!(
            classify("Mozilla Public License Version 2.0"),
            Some("MPL-2.0")
        );
        assert_eq!(classify("All rights reserved. Contact us for terms."), None);
    }

    #[test]
    fn module_cache_paths_escape_capitals() {
        assert_eq!(
            escape_module("github.com/BurntSushi/toml"),
            "github.com/!burnt!sushi/toml"
        );
        let d = module_dir(Path::new("/m"), "github.com/BurntSushi/toml", "v1.5.0");
        assert_eq!(d, PathBuf::from("/m/github.com/!burnt!sushi/toml@v1.5.0"));
    }

    #[test]
    fn several_licence_files_join_with_and() {
        let d = std::env::temp_dir().join(format!("sky-licences-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(detect(&d), None, "no licence file is no licence");
        std::fs::write(
            d.join("LICENSE-MIT"),
            "Permission is hereby granted, free of charge, to any person obtaining a copy",
        )
        .unwrap();
        std::fs::write(
            d.join("LICENSE-APACHE"),
            "Apache License\nVersion 2.0, January 2004",
        )
        .unwrap();
        assert_eq!(detect(&d).as_deref(), Some("Apache-2.0 AND MIT"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
