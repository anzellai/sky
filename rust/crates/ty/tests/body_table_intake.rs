//! One type table for every def of a lowering (#350 cause 5, v0.32.5 P3):
//! [`ty::BodyTableIntake`] re-interns each def's own table into one shared
//! table, and every value read back is the value the def's table held.
//!
//! A property test over seeded random type sets: many defs whose types share
//! sub-trees (a large record standing in for a `Model`, records, arrows,
//! applications, tuples, open rows), each built as its own [`ty::BodyTypes`],
//! then taken in by one intake. For each def and each key, the result,
//! signature, expression and local types are equal before and after; every
//! def shares one table; the shared table holds no more nodes than the def
//! tables together, and a sub-tree all defs share is stored once.

use std::collections::HashMap;

use base::Name;
use hir::{ExprId, LocalId};
use la_arena::RawIdx;
use ty::{BodyTableIntake, BodyTypes, Ty};

/// A small deterministic generator (no dependency, reproducible by seed).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn model(width: usize) -> Ty {
    Ty::Record(
        (0..width)
            .map(|i| {
                (
                    Name::new(&format!("f{i:03}")),
                    match i % 3 {
                        0 => Ty::app("Int", vec![]),
                        1 => Ty::app("String", vec![]),
                        _ => Ty::app("List", vec![Ty::app("Int", vec![])]),
                    },
                )
            })
            .collect(),
        None,
    )
}

fn gen(r: &mut Lcg, depth: u32, shared: &Ty) -> Ty {
    let leaf = depth == 0;
    match if leaf { r.below(4) } else { r.below(10) } {
        0 => Ty::var(&format!("a{}", r.below(3))),
        1 => Ty::Unit,
        2 => Ty::app(["Int", "String", "Bool"][r.below(3) as usize], vec![]),
        3 => shared.clone(),
        4 => Ty::Fun(
            Box::new(gen(r, depth - 1, shared)),
            Box::new(gen(r, depth - 1, shared)),
        ),
        5 => Ty::app("Maybe", vec![gen(r, depth - 1, shared)]),
        6 => Ty::Tuple(vec![gen(r, depth - 1, shared), gen(r, depth - 1, shared)]),
        7 => Ty::Record(
            vec![
                (Name::new("x"), gen(r, depth - 1, shared)),
                (Name::new("y"), gen(r, depth - 1, shared)),
            ],
            (r.below(2) == 0).then(|| Name::new("row")),
        ),
        8 => Ty::Error,
        _ => Ty::app(
            "Cmd",
            vec![Ty::Tuple(vec![shared.clone(), gen(r, depth - 1, shared)])],
        ),
    }
}

fn eid(i: u32) -> ExprId {
    ExprId::from_raw(RawIdx::from(i))
}

struct Def {
    result: Option<Ty>,
    signature: Option<Ty>,
    exprs: HashMap<ExprId, Ty>,
    locals: HashMap<LocalId, Ty>,
}

fn defs(seed: u64, n: usize, shared: &Ty) -> Vec<Def> {
    let mut r = Lcg(seed);
    (0..n)
        .map(|_| {
            let exprs = (0..r.below(12) as u32)
                .map(|i| (eid(i), gen(&mut r, 4, shared)))
                .collect();
            let locals = (0..r.below(5) as u32)
                .map(|i| (LocalId(i), gen(&mut r, 3, shared)))
                .collect();
            let result = (r.below(5) != 0).then(|| gen(&mut r, 4, shared));
            let signature = result
                .clone()
                .map(|t| Ty::Fun(Box::new(shared.clone()), Box::new(t)));
            Def {
                result,
                signature,
                exprs,
                locals,
            }
        })
        .collect()
}

#[test]
fn reintern_keeps_every_value_and_shares_one_table() {
    for seed in 0..64u64 {
        let shared = model(40 + (seed as usize % 7));
        let ds = defs(seed, 1 + (seed as usize % 9) * 3, &shared);
        let tables: Vec<BodyTypes> = ds
            .iter()
            .map(|d| {
                BodyTypes::new(
                    d.result.clone(),
                    d.signature.clone(),
                    d.exprs.clone(),
                    d.locals.clone(),
                )
            })
            .collect();
        let separate: usize = tables.iter().map(BodyTypes::distinct_type_nodes).sum();
        let mut intake = BodyTableIntake::new();
        for (i, t) in tables.into_iter().enumerate() {
            assert_eq!(intake.add(t), i, "intake order");
        }
        let out = intake.freeze();
        assert_eq!(out.len(), ds.len());
        for (d, t) in ds.iter().zip(&out) {
            assert!(t.shares_table(&out[0]), "seed {seed}: one table");
            assert_eq!(t.result(), d.result, "seed {seed}: result");
            assert_eq!(t.signature(), d.signature, "seed {seed}: signature");
            assert_eq!(t.expr_count(), d.exprs.len());
            for (k, v) in &d.exprs {
                assert_eq!(t.expr(*k).as_ref(), Some(v), "seed {seed}: expr");
            }
            for (k, v) in &d.locals {
                assert_eq!(t.local(*k).as_ref(), Some(v), "seed {seed}: local");
            }
            let mut got: Vec<(ExprId, Ty)> = t.exprs().collect();
            got.sort_by_key(|(k, _)| u32::from(k.into_raw()));
            let mut want: Vec<(ExprId, Ty)> =
                d.exprs.iter().map(|(k, v)| (*k, v.clone())).collect();
            want.sort_by_key(|(k, _)| u32::from(k.into_raw()));
            assert_eq!(got, want);
        }
        let joint = out[0].distinct_type_nodes();
        assert!(joint <= separate, "seed {seed}: {joint} > {separate}");
        if ds.len() > 1 {
            // The `Model` every def mentions is stored once, not once per def.
            let width = match &shared {
                Ty::Record(fs, _) => fs.len(),
                _ => unreachable!(),
            };
            assert!(joint < separate || separate < 2 * width, "seed {seed}");
        }
    }
}

#[test]
fn freezing_an_empty_intake_gives_nothing() {
    assert!(BodyTableIntake::new().freeze().is_empty());
}
