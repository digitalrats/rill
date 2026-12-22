//! OS-thread concurrency: a world per thread, sharing only the STM store.
//!
//! # The rule this implements
//!
//! Data crosses a thread boundary ONLY through STM and actor queues. A `Value`
//! never does: it names one thread's arena (`ArenaRef`), a page pool
//! (`RegionHandle` over `Rc`), and `Rc`-counted built-in instances. So each
//! thread owns a `WorldState`, and the only shared object is the
//! [`StmStore`](crate::stm::StmStore).
//!
//! # Why `Arc<Mutex<..>>` around the store is not a lock on the body
//!
//! The store's lock is held only while VALIDATING and COMMITTING a transaction
//! (a pure-data comparison plus a vector of writes). A transaction body runs with
//! no lock held, and a conflicting commit makes it re-run. That is the whole
//! point of STM: contention costs a retry, not a blocked thread.

use std::sync::Arc;
use std::thread;

use crate::stm::StmStore;

/// How much stack one interpreter thread needs.
///
/// The value interpreter is recursive (`run_call` → `run_blocks` →
/// `exec_value_instr` → `run_call`), and a nested program costs a few hundred
/// KiB per level in a debug build. The tests elsewhere use 32 MiB for the same
/// reason; a thread with the default 8 MiB overflows on a moderately deep
/// program.
const STACK: usize = 32 * 1024 * 1024;

/// A `TVar` created by one thread is usable by another: the store is the shared
/// medium, and a handle is just an index into it.
#[test]
fn a_tvar_handle_is_usable_from_another_thread() {
    let store = Arc::new(StmStore::new());
    // Create on this thread, committed.
    let tv = store.new_var(Some(crate::shared_value::SharedValue::Double(41.0)));
    let store2 = Arc::clone(&store);
    let h = thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            // Read and bump in another thread.
            let mut log = crate::stm::TxLog::default();
            let (val, ver) = store2.get(tv).expect("tvar").read();
            log.note_read(tv, ver);
            let cur = match val.as_deref() {
                Some(crate::shared_value::SharedValue::Double(d)) => *d,
                _ => 0.0,
            };
            log.write(
                tv,
                Arc::new(crate::shared_value::SharedValue::Double(cur + 1.0)),
            );
            assert!(log.try_commit(&store2), "a fresh attempt commits");
        })
        .expect("spawn");
    h.join().expect("worker");

    let (val, _) = store.get(tv).expect("tvar").read();
    match val.as_deref() {
        Some(crate::shared_value::SharedValue::Double(d)) => {
            assert_eq!(*d, 42.0, "the other thread's commit is visible here")
        }
        other => panic!("unexpected {other:?}"),
    }
}
