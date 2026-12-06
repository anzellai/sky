//! `xtask bench-gen` — write the build-speed benchmark app.
//!
//! ```text
//! cargo run -p xtask -- bench-gen --fields N --arms M --modules K --seed S [--spa] [--distinct-types [--point-free] [--tuple-results]] --out DIR
//! ```
//!
//! `--spa` adds the shapes of a large Sky.Spa app (#350). `--distinct-types`
//! gives each whole-model payload builder (`stampK`, `auditK`) a type of its
//! own (#350, v0.32.5); without it the output is unchanged. `--point-free`
//! (with `--distinct-types`) writes those builders point-free, and
//! `--tuple-results` (with `--distinct-types`) gives each a tuple result over
//! `Model`, `( Model, { outK : String } )`.
//!
//! The generator is `bench_app.rs`; see its docs for the app's shape.

use crate::bench_app::{write, Params};
use std::path::Path;

/// `xtask bench-gen` entry point.
pub fn run(args: &[String]) -> i32 {
    match parse_args(args) {
        Ok((params, out)) => match write(params, Path::new(&out)) {
            Ok(lines) => {
                println!(
                    "bench-gen: wrote {out} (fields {}, arms {}, modules {}, seed {}{}{}{}{}): {lines} .sky lines",
                    params.fields,
                    params.arms,
                    params.modules,
                    params.seed,
                    if params.spa { ", spa" } else { "" },
                    if params.distinct { ", distinct types" } else { "" },
                    if params.point_free { ", point-free" } else { "" },
                    if params.tuple_results { ", tuple results" } else { "" }
                );
                0
            }
            Err(e) => {
                eprintln!("bench-gen: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("bench-gen: {e}");
            eprintln!(
                "usage: xtask bench-gen --fields N --arms M --modules K --seed S [--spa] \
                 [--distinct-types [--point-free] [--tuple-results]] --out DIR"
            );
            2
        }
    }
}

fn parse_args(args: &[String]) -> Result<(Params, String), String> {
    let mut fields = None;
    let mut arms = None;
    let mut modules = None;
    let mut seed = None;
    let mut out = None;
    let mut spa = false;
    let mut distinct = false;
    let mut point_free = false;
    let mut tuple_results = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--spa" {
            spa = true;
            continue;
        }
        if a == "--distinct-types" {
            distinct = true;
            continue;
        }
        if a == "--point-free" {
            point_free = true;
            continue;
        }
        if a == "--tuple-results" {
            tuple_results = true;
            continue;
        }
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        let mut value = || -> Result<String, String> {
            match &inline {
                Some(v) => Ok(v.clone()),
                None => it.next().cloned().ok_or(format!("{key} needs a value")),
            }
        };
        let num = |v: String| -> Result<u64, String> {
            v.parse::<u64>()
                .map_err(|_| format!("{key}: `{v}` is not a whole number"))
        };
        match key {
            "--fields" => fields = Some(num(value()?)? as usize),
            "--arms" => arms = Some(num(value()?)? as usize),
            "--modules" => modules = Some(num(value()?)? as usize),
            "--seed" => seed = Some(num(value()?)?),
            "--out" => out = Some(value()?),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    let params = Params {
        fields: fields.ok_or("--fields is required")?,
        arms: arms.ok_or("--arms is required")?,
        modules: modules.ok_or("--modules is required")?,
        seed: seed.unwrap_or(1),
        spa,
        distinct,
        point_free,
        tuple_results,
    };
    params.validate()?;
    Ok((params, out.ok_or("--out is required")?))
}

#[cfg(test)]
mod tests {
    use crate::bench_app::*;

    fn p(fields: usize, arms: usize, modules: usize, seed: u64) -> Params {
        Params {
            fields,
            arms,
            modules,
            seed,
            spa: false,
            distinct: false,
            point_free: false,
            tuple_results: false,
        }
    }

    #[test]
    fn the_output_is_a_function_of_the_parameters() {
        let a = generate(p(30, 40, 9, 7)).unwrap();
        let b = generate(p(30, 40, 9, 7)).unwrap();
        assert_eq!(a, b);
        let c = generate(p(30, 40, 9, 8)).unwrap();
        assert_ne!(a, c, "the seed must change the app");
    }

    #[test]
    fn it_has_the_requested_size() {
        let files = generate(p(50, 60, 10, 3)).unwrap();
        // K modules: five fixed + the sections.
        let modules = files.keys().filter(|k| k.ends_with(".sky")).count();
        assert_eq!(modules, 10);
        let state = &files["src/State.sky"];
        let model = state.split("type Msg").next().unwrap();
        assert_eq!(model.matches("\n    , f").count(), 50, "{model}");
        let msg = state
            .split("type Msg")
            .nth(1)
            .unwrap()
            .split("init :")
            .next()
            .unwrap();
        // M generated constructors + sign-in + sign-out.
        assert_eq!(msg.matches("\n    | ").count() + 1, 62, "{msg}");
        // Every kind of field and arm is present.
        for t in [
            "String",
            "Int",
            "Maybe String",
            "List Item",
            "Dict String Int",
            "Profile",
            "Bool",
        ] {
            assert!(model.contains(&format!(" : {t}\n")), "no {t} field");
        }
        let main = &files["src/Main.sky"];
        for needle in [
            "Cmd.perform (Persist.countItems ())",
            "(stamp",
            "Ui.onSubmit SubmitSignIn",
            "renameProfile s model.f",
            "Dict.insert s",
        ] {
            assert!(main.contains(needle), "no `{needle}` in Main");
        }
    }

    #[test]
    fn sections_form_a_layered_import_chain() {
        let files = generate(p(20, 20, 8, 1)).unwrap();
        assert!(!files["src/View/Section1.sky"].contains("import View.Section"));
        for j in 2..=3 {
            assert!(files[&format!("src/View/Section{j}.sky")]
                .contains(&format!("import View.Section{} as Prev", j - 1)));
        }
    }

    #[test]
    fn the_spa_option_adds_the_large_sky_spa_shapes() {
        let plain = generate(p(40, 40, 8, 1)).unwrap();
        let files = generate(Params {
            spa: true,
            ..p(40, 40, 8, 1)
        })
        .unwrap();
        assert!(files["sky.toml"].contains("target = \"web:app\""));
        assert!(!plain["sky.toml"].contains("[app]"));
        assert!(files["src/Domain.sky"].contains("type alias Account =\n    { profile : Profile"));
        assert!(files["src/State.sky"].contains(" : Account\n"));
        assert!(files["src/Domain.sky"].contains("type alias Org =\n    { owner : Account"));
        assert!(files["src/State.sky"].contains(" : Org\n"));
        assert!(files["src/State.sky"].contains(" : Model -> String\naudit"));
        let main = &files["src/Main.sky"];
        for needle in [
            "Nav.scrollIntoView \"f",
            "List.foldl (\\it m -> { m | f",
            "Persist.createItem (stampAll next)",
            "setPlan s model.f",
            "setTheme s model.f",
            "                    audit",
        ] {
            assert!(main.contains(needle), "no `{needle}` in the spa Main");
            assert!(
                !plain["src/Main.sky"].contains(needle),
                "`{needle}` without spa"
            );
        }
        assert!(generate(Params {
            spa: true,
            ..p(8, 40, 8, 1)
        })
        .is_err());
        assert!(generate(Params {
            spa: true,
            ..p(40, 17, 8, 1)
        })
        .is_err());
    }

    #[test]
    fn the_distinct_option_gives_each_payload_builder_its_own_type() {
        let base = Params {
            spa: true,
            ..p(40, 40, 8, 1)
        };
        let plain = generate(base).unwrap();
        let files = generate(Params {
            distinct: true,
            ..base
        })
        .unwrap();
        let state = &files["src/State.sky"];
        let main = &files["src/Main.sky"];
        // Every stampK / auditK returns its own record, and each call reads
        // its own field.
        let builders: Vec<&str> = state
            .lines()
            .filter(|l| (l.starts_with("stamp") || l.starts_with("audit")) && l.contains(" : "))
            .filter(|l| !l.starts_with("stampAll"))
            .collect();
        assert!(builders.len() >= 4, "{builders:?}");
        for l in &builders {
            let name = l.split(' ').next().unwrap();
            let i = name.trim_start_matches("stamp").trim_start_matches("audit");
            assert_eq!(
                *l,
                format!("{name} : Model -> {{ out{i} : String }}"),
                "a builder with the shared type"
            );
            assert!(
                main.contains(&format!("({name} model).out{i}")),
                "no call of {name} reading out{i}"
            );
        }
        // Only the two modules that hold or call the builders change.
        for (path, text) in &plain {
            if path != "src/State.sky" && path != "src/Main.sky" {
                assert_eq!(text, &files[path], "{path} changed");
            }
        }
        assert!(!plain["src/State.sky"].contains("out"));
    }

    #[test]
    fn the_point_free_option_writes_each_payload_builder_without_a_parameter() {
        let distinct = Params {
            spa: true,
            distinct: true,
            ..p(40, 40, 8, 1)
        };
        let plain = generate(distinct).unwrap();
        let files = generate(Params {
            point_free: true,
            ..distinct
        })
        .unwrap();
        let state = &files["src/State.sky"];
        let lines: Vec<&str> = state.lines().collect();
        let mut builders = 0;
        for (k, l) in lines.iter().enumerate() {
            if !(l.starts_with("stamp") || l.starts_with("audit")) || !l.contains(" : ") {
                continue;
            }
            if l.starts_with("stampAll") {
                continue;
            }
            let name = l.split(' ').next().unwrap();
            assert_eq!(lines[k + 1], format!("{name} ="), "{name} has a parameter");
            assert_eq!(lines[k + 2], "    \\model ->", "{name} is not a lambda");
            builders += 1;
        }
        assert!(builders >= 4, "{builders} builders");
        // Only the builders' module changes.
        for (path, text) in &plain {
            if path != "src/State.sky" {
                assert_eq!(text, &files[path], "{path} changed");
            }
        }
        assert!(generate(Params {
            point_free: true,
            ..p(40, 40, 8, 1)
        })
        .is_err());
    }

    #[test]
    fn the_tuple_results_option_returns_a_tuple_over_model() {
        let distinct = Params {
            spa: true,
            distinct: true,
            ..p(40, 40, 8, 1)
        };
        let plain = generate(distinct).unwrap();
        let files = generate(Params {
            tuple_results: true,
            ..distinct
        })
        .unwrap();
        let state = &files["src/State.sky"];
        let mut builders = 0;
        for l in state.lines() {
            if (l.starts_with("stamp") || l.starts_with("audit"))
                && !l.starts_with("stampAll")
                && l.contains(" : ")
            {
                let k = l
                    .split(' ')
                    .next()
                    .unwrap()
                    .trim_start_matches(char::is_alphabetic);
                assert!(
                    l.ends_with(&format!(": Model -> ( Model, {{ out{k} : String }} )")),
                    "{l}"
                );
                builders += 1;
            }
        }
        assert!(builders >= 4, "{builders} builders");
        assert!(files["src/Main.sky"].contains("(Tuple.second (stamp"));
        assert!(files["src/Main.sky"].contains("import Sky.Core.Tuple as Tuple"));
        for (path, text) in &plain {
            if path != "src/State.sky" && path != "src/Main.sky" {
                assert_eq!(text, &files[path], "{path} changed");
            }
        }
        assert!(generate(Params {
            tuple_results: true,
            ..p(40, 40, 8, 1)
        })
        .is_err());
    }

    /// The options default off and leave the output as it was before them:
    /// a digest of the whole app, written before `distinct` existed.
    #[test]
    fn the_default_output_is_unchanged() {
        let digest = |params: Params| -> u64 {
            // FNV-1a over every path and text, in path order.
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for (path, text) in generate(params).unwrap() {
                for b in path.bytes().chain([0]).chain(text.bytes()).chain([0]) {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100_0000_01b3);
                }
            }
            h
        };
        assert_eq!(digest(p(30, 40, 9, 7)), PLAIN_DIGEST, "spa off");
        assert_eq!(
            digest(Params {
                spa: true,
                ..p(24, 24, 16, 1)
            }),
            SPA_DIGEST,
            "spa on"
        );
    }

    // v0.33.0 P10b (38c351888): the generated `app` now ends with
    // `App.withPublicRpc [ … ]` and `App.withClientInput [ … ]` (the trust
    // gate, docs/skyspa/auto-split.md §7). Those two lines are the whole
    // difference against the previous digests (0x69f8_3a8e_2354_f178 and
    // 0x5b33_cf2d_6b6b_844b), checked by diffing both outputs (P15b).
    // v0.33.0 (8740cc0cc): `Auth.login` takes the password as a `Secret`,
    // so the generated `signIn` wraps it with `Secret.fromString` and the
    // module imports `Sky.Core.Secret`. That change is the whole difference
    // against the previous digests (0x83cd_3c49_29ec_60b9 and
    // 0xd39e_cb9e_cce1_52a7): with it reverted, both match again.
    const PLAIN_DIGEST: u64 = 0xa6e3_c38b_7061_b1e2;
    const SPA_DIGEST: u64 = 0xfe92_d37b_e637_396c;

    #[test]
    fn small_inputs_are_refused() {
        assert!(generate(p(6, 20, 8, 1)).is_err());
        assert!(generate(p(20, 11, 8, 1)).is_err());
        assert!(generate(p(20, 20, 5, 1)).is_err());
    }
}
