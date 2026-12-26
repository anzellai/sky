//! Index-parallel runs for in-process gate bodies.
//!
//! The ill-typed generator (`illtyped`, `illtyped-deep`) and the reject matrix
//! (`corpus-reject`) check each program in process, and a program's verdict is
//! a pure function of its index and the parsed stdlib. They used to check one
//! program after another on one core of a 4-core CI runner. [`run_indexed`]
//! checks them on several threads, each with its own state (its own parsed
//! stdlib), and gives the results back in index order, so a report is the
//! same on any number of threads.
//!
//! A falsifier's MUTATED run only has to show its gate goes red
//! (`harness::mutated_run`). The caller then passes a `stop` predicate: once
//! one result satisfies it, no thread takes a new index. A baseline passes
//! `|_| false` and runs every index.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The stack each worker thread gets. The checker recurses over the program,
/// and a spawned thread's default (2 MiB) is smaller than the main thread's
/// 8 MiB, so a worker gets more than the main thread had.
pub const WORKER_STACK: usize = 64 * 1024 * 1024;

/// Worker threads for `count` items: the host's cores, at most 8.
pub fn workers(count: usize) -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8)
        .min(count.max(1))
}

/// Run `f(state, i)` for `i` in `0..count` on [`workers`] threads, each with
/// its own `init()` state. Returns `(i, result)` sorted by `i`. Once a result
/// satisfies `stop`, the threads take no new index (the results already taken
/// are still returned), so the output then holds a prefix-free subset.
pub fn run_indexed<S, R, I, F, P>(count: usize, init: I, f: F, stop: P) -> Vec<(usize, R)>
where
    I: Fn() -> S + Sync,
    F: Fn(&S, usize) -> R + Sync,
    P: Fn(&R) -> bool + Sync,
    R: Send,
{
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let n = workers(count);
    let mut out: Vec<(usize, R)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..n)
            .map(|w| {
                let (next, stopped, init, f, stop) = (&next, &stopped, &init, &f, &stop);
                std::thread::Builder::new()
                    .name(format!("par-{w}"))
                    .stack_size(WORKER_STACK)
                    .spawn_scoped(s, move || {
                        let state = init();
                        let mut mine = Vec::new();
                        while !stopped.load(Ordering::SeqCst) {
                            let i = next.fetch_add(1, Ordering::SeqCst);
                            if i >= count {
                                break;
                            }
                            let r = f(&state, i);
                            if stop(&r) {
                                stopped.store(true, Ordering::SeqCst);
                            }
                            mine.push((i, r));
                        }
                        mine
                    })
                    .expect("spawn a worker thread")
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("a worker thread panicked"))
            .collect()
    });
    out.sort_by_key(|(i, _)| *i);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_index_runs_once_in_order() {
        let out = run_indexed(1000, || 7u64, |s, i| i as u64 * s, |_| false);
        assert_eq!(out.len(), 1000);
        for (k, (i, v)) in out.iter().enumerate() {
            assert_eq!(*i, k);
            assert_eq!(*v, k as u64 * 7);
        }
    }

    #[test]
    fn a_stop_ends_the_run_early_and_keeps_the_stopping_result() {
        let out = run_indexed(100_000, || (), |_, i| i, |r| *r == 3);
        assert!(out.iter().any(|(i, _)| *i == 3));
        assert!(out.len() < 100_000);
    }
}
