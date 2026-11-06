//! STM store semantics, measured against GHC 9.10.3.
//!
//! Each test pins a behaviour GHC exhibits, so the module cannot drift into
//! something that merely "works" for one thread.
//!
//! The concurrency test is the important one: it is the only check that the
//! optimistic protocol is actually atomic, and it caught a real lost-update bug
//! (249 of 400 increments) that no single-threaded test could see.

use rill_lang::shared_value::SharedValue;
use rill_lang::stm::{StmStore, TxLog};
use std::sync::Arc;

fn int(store: &StmStore, id: rill_lang::stm::TVarId) -> i64 {
    let (v, _) = store.get(id).expect("tvar").read();
    match v.as_deref() {
        Some(SharedValue::Int(i)) => *i,
        other => panic!("expected an Int, got {other:?}"),
    }
}

/// A write that is never committed leaves the variable untouched.
///
/// GHC: `atomically $ orElse (writeTVar a 42 >> retry) (writeTVar b 7)` leaves
/// `a` at 0 — measured on 9.10.3.
#[test]
fn an_abandoned_write_leaves_no_trace() {
    let store = StmStore::new();
    let a = store.new_var(Some(SharedValue::Int(0)));

    let mut log = TxLog::default();
    log.write(a, Arc::new(SharedValue::Int(42)));
    drop(log); // the attempt is abandoned, as `retry` does

    assert_eq!(
        int(&store, a),
        0,
        "an uncommitted write must not be visible"
    );
}

/// A commit applies its writes and bumps the version.
#[test]
fn a_commit_applies_and_bumps_the_version() {
    let store = StmStore::new();
    let a = store.new_var(Some(SharedValue::Int(0)));

    let mut log = TxLog::default();
    log.write(a, Arc::new(SharedValue::Int(7)));
    assert!(log.try_commit(&store), "a fresh attempt must commit");
    assert_eq!(int(&store, a), 7);

    let (_, version) = store.get(a).expect("tvar").read();
    assert!(version >= 1, "a commit must bump the version");
}

/// An attempt whose READ set moved must not commit.
#[test]
fn a_stale_attempt_is_refused() {
    let store = StmStore::new();
    let a = store.new_var(Some(SharedValue::Int(0)));

    // Attempt 1 reads `a`.
    let mut mine = TxLog::default();
    let (_, v) = store.get(a).expect("tvar").read();
    mine.note_read(a, v);

    // Another attempt commits first.
    let mut other = TxLog::default();
    other.write(a, Arc::new(SharedValue::Int(9)));
    assert!(other.try_commit(&store), "the first committer wins");

    // Mine wrote from the stale snapshot, so it must be refused — and must not
    // have applied anything.
    mine.write(a, Arc::new(SharedValue::Int(100)));
    assert!(!mine.try_commit(&store), "a stale attempt must be refused");
    assert_eq!(int(&store, a), 9, "the refused attempt wrote nothing");
}

/// THE concurrency check: N threads × M increments must total N×M.
///
/// This is what proves validation and mutation are atomic with respect to each
/// other. With validation and commit under SEPARATE locks the same program
/// reports 249 of 400 (measured), because two attempts validate against the same
/// snapshot and then both commit.
#[test]
fn concurrent_increments_are_not_lost() {
    let store = Arc::new(StmStore::new());
    let counter = store.new_var(Some(SharedValue::Int(0)));
    const THREADS: usize = 4;
    const PER_THREAD: usize = 100;

    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                for _ in 0..PER_THREAD {
                    loop {
                        let mut log = TxLog::default();
                        let tv = store.get(counter).expect("tvar");
                        let (val, ver) = tv.read();
                        log.note_read(counter, ver);
                        let cur = match val.as_deref() {
                            Some(SharedValue::Int(i)) => *i,
                            _ => 0,
                        };
                        log.write(counter, Arc::new(SharedValue::Int(cur + 1)));
                        if log.try_commit(&store) {
                            break;
                        }
                    }
                }
            })
        })
        .collect();

    for h in handles {
        h.join().expect("worker thread");
    }

    assert_eq!(
        int(&store, counter),
        (THREADS * PER_THREAD) as i64,
        "every increment must land exactly once"
    );
}

/// Independent variables do not interfere: two threads on two variables both
/// commit without retrying each other out.
#[test]
fn independent_variables_do_not_conflict() {
    let store = Arc::new(StmStore::new());
    let a = store.new_var(Some(SharedValue::Int(0)));
    let b = store.new_var(Some(SharedValue::Int(0)));

    let mut handles = Vec::new();
    for (var, val) in [(a, 11), (b, 22)] {
        let store = Arc::clone(&store);
        handles.push(std::thread::spawn(move || {
            let mut log = TxLog::default();
            let (_, ver) = store.get(var).expect("tvar").read();
            log.note_read(var, ver);
            log.write(var, Arc::new(SharedValue::Int(val)));
            assert!(log.try_commit(&store), "disjoint write sets must commit");
        }));
    }
    for h in handles {
        h.join().expect("worker");
    }
    assert_eq!(int(&store, a), 11);
    assert_eq!(int(&store, b), 22);
}
