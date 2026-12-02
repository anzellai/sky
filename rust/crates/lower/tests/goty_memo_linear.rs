//! #350 C8: a memo of Go types holds each large Go type in one copy at most.
//!
//! The lowerer maps a type to Go node by node and memoises each node's Go
//! type (`sky_ty_ref_to_go_with`'s per-def memo, `TypeEnv::goty_cache` for
//! the owned path). A memo entry is an owned copy, and a curried constructor
//! of a record of n fields is n nested functions, each a node: the memo held
//! a copy of each of the n suffixes, n²/2 Go type nodes. For the frontend leg
//! of the build memory gate's app (a Model of 320 fields) that was about 7 MB
//! of the leg's peak, and the leg grew faster than the app.
//!
//! The memos still give the same Go type (checked against the plain owned
//! path, also for a suffix asked for after the whole chain), and now hold a
//! number of nodes linear in the chain.

use base::Name;
use lower::goty::{sky_ty_ref_to_go_in, sky_ty_to_go_in, TypeEnv};
use std::collections::HashMap;
use ty::tytable::TyTableBuilder;
use ty::Ty;

fn app0(n: &str) -> Ty {
    Ty::App(Name::new(n), vec![])
}

/// `Int -> String -> Int -> … -> Model`, `n` arrows.
fn curried(n: usize) -> Ty {
    let mut t = app0("Model");
    for i in (0..n).rev() {
        let arg = if i % 2 == 0 {
            app0("Int")
        } else {
            app0("String")
        };
        t = Ty::Fun(Box::new(arg), Box::new(t));
    }
    t
}

fn suffix(t: &Ty, k: usize) -> &Ty {
    let mut t = t;
    for _ in 0..k {
        match t {
            Ty::Fun(_, b) => t = b,
            _ => panic!("not a function"),
        }
    }
    t
}

const N: usize = 400;

#[test]
fn the_table_path_memo_holds_a_curried_constructor_once() {
    let env = TypeEnv::default();
    let t = curried(N);
    let mut b = TyTableBuilder::new();
    let whole = b.intern(&t);
    let mid = b.intern(suffix(&t, N / 2));
    let table = b.finish();
    let mut memo = HashMap::new();
    let g = sky_ty_ref_to_go_in(&table, whole, &env, Some("Main"), &mut memo);
    assert_eq!(g, sky_ty_to_go_in(&t, &env, Some("Main")));
    let held: usize = memo.values().map(|g| g.node_count()).sum();
    // The whole chain is 2N + 1 nodes; one copy of it and the small leaves.
    assert!(
        held <= 4 * (2 * N + 1),
        "the memo holds {held} Go type nodes for a chain of {} (one copy per suffix is quadratic)",
        2 * N + 1
    );
    // A suffix asked for by itself, after the chain, is the same Go type.
    let again = sky_ty_ref_to_go_in(&table, mid, &env, Some("Main"), &mut memo);
    assert_eq!(
        again,
        sky_ty_to_go_in(suffix(&t, N / 2), &env, Some("Main"))
    );
    let again_whole = sky_ty_ref_to_go_in(&table, whole, &env, Some("Main"), &mut memo);
    assert_eq!(again_whole, g);
    let held: usize = memo.values().map(|g| g.node_count()).sum();
    assert!(held <= 8 * (2 * N + 1), "after the suffix: {held} nodes");
}

#[test]
fn the_owned_path_cache_holds_a_curried_constructor_once() {
    let env = TypeEnv::default();
    env.goty_cache.borrow_mut().count_values();
    let t = curried(N);
    let g = sky_ty_to_go_in(&t, &env, Some("Main"));
    let held = env.goty_cache.borrow().value_nodes();
    assert!(
        held <= 4 * (2 * N + 1),
        "the go_ty cache holds {held} Go type nodes for a chain of {}",
        2 * N + 1
    );
    // The same answers from the cache and from a fresh environment.
    let fresh = TypeEnv::default();
    assert_eq!(g, sky_ty_to_go_in(&t, &fresh, Some("Main")));
    let s = suffix(&t, N / 2);
    assert_eq!(
        sky_ty_to_go_in(s, &env, Some("Main")),
        sky_ty_to_go_in(s, &TypeEnv::default(), Some("Main"))
    );
    assert_eq!(sky_ty_to_go_in(&t, &env, Some("Main")), g);
}
