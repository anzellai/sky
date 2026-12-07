//! v0.33.0: the `sky fuzz --forge` effect counter (runtime-go/rt/spa_fuzz.go)
//! and the Sky.Spa trust gate (`project::spa_trust`) name the same families.
//!
//! The gate refuses an unguarded arm that reaches any server effect family
//! except a short exemption list. The forge counter used to count five span
//! families only, so a forged call that sent email, wrote the cache or
//! published to a topic made no effect the forge could see. Each guarded
//! family must now be counted by a span, at the kernel, or by the arm marker
//! the split puts before `update` (`forgeArmFamilies`, with the reason no
//! span or kernel can count it), and a kernel-counted family must count every
//! one of its kernels.

use std::collections::BTreeSet;
use std::path::PathBuf;

fn rt_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../runtime-go/rt")
}

/// The quoted names of a Go `var <name> = ...{ ... }` block: map keys
/// (`"Db": "…"`) or slice items (`"Cache", "Email"`).
fn go_names(src: &str, var: &str) -> BTreeSet<String> {
    let start = src
        .find(&format!("var {var} = "))
        .unwrap_or_else(|| panic!("spa_fuzz.go has no `var {var}`"));
    let body = &src[start..];
    let open = body.find('{').expect("open brace");
    let close = body.find("\n}").expect("close brace");
    let block = &body[open + 1..close];
    let mut out = BTreeSet::new();
    for line in block.lines() {
        let line = line.trim();
        if line.starts_with("//") {
            continue;
        }
        if line.contains("\":") {
            // A map entry: the key is the first quoted string.
            if let Some(k) = line.split('"').nth(1) {
                out.insert(k.to_string());
            }
        } else {
            for (i, part) in line.split('"').enumerate() {
                if i % 2 == 1 {
                    out.insert(part.to_string());
                }
            }
        }
    }
    out
}

#[test]
fn forge_counter_covers_every_guarded_family() {
    let src = std::fs::read_to_string(rt_dir().join("spa_fuzz.go")).expect("read spa_fuzz.go");
    let span = go_names(&src, "forgeSpanFamilies");
    let kernel = go_names(&src, "forgeKernelFamilies");
    let arm = go_names(&src, "forgeArmFamilies");
    let guarded: BTreeSet<String> = project::spa_partition::server_effect_families()
        .into_iter()
        .filter(|f| project::spa_trust::is_guarded_effect(f))
        .map(str::to_string)
        .collect();
    let mut seen = BTreeSet::new();
    for (name, set) in [
        ("forgeSpanFamilies", &span),
        ("forgeKernelFamilies", &kernel),
        ("forgeArmFamilies", &arm),
    ] {
        for f in set {
            assert!(
                guarded.contains(f),
                "{name} lists `{f}`, which the trust gate does not guard"
            );
            assert!(seen.insert(f.clone()), "`{f}` is listed twice");
        }
    }
    let missing: Vec<&String> = guarded.difference(&seen).collect();
    assert!(
        missing.is_empty(),
        "guarded families the forge counter counts by no span, kernel or arm marker: {missing:?}"
    );
}

#[test]
fn every_kernel_of_a_kernel_counted_family_counts() {
    let src = std::fs::read_to_string(rt_dir().join("spa_fuzz.go")).expect("read spa_fuzz.go");
    let kernel = go_names(&src, "forgeKernelFamilies");
    let mut missing = Vec::new();
    let mut counted = 0;
    for e in std::fs::read_dir(rt_dir()).expect("read rt") {
        let path = e.expect("entry").path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if !name.ends_with(".go") || name.ends_with("_test.go") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            let Some(rest) = l.strip_prefix("func ") else {
                continue;
            };
            let Some((family, _)) = rest.split_once('_') else {
                continue;
            };
            if !kernel.contains(family) || !l.ends_with(") any {") {
                continue;
            }
            let sym: String = rest.chars().take_while(|c| *c != '(').collect();
            // The count is the first statement, or the second after the
            // StackGuard() a kernel that recurses or calls a function opens with.
            let want = format!("spaForgeKernel(\"{sym}\")");
            let at = |k: usize| lines.get(i + k).map(|n| n.trim());
            if at(1) == Some(want.as_str())
                || (at(1) == Some("StackGuard()") && at(2) == Some(want.as_str()))
            {
                counted += 1;
            } else {
                missing.push(format!("{name}: {sym}"));
            }
        }
    }
    assert!(missing.is_empty(), "kernels that do not count: {missing:?}");
    assert!(counted >= 40, "only {counted} kernels counted");
}
