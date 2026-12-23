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

/// `forkIO` creates a child world inside the same singleton `Vm`: the child
/// owns its own moniker, region stack, stream table and console copy, while
/// the `StmStore` is shared. The parent observes the child's committed TVar,
/// and the child's console/stream allocations never appear in the parent.
#[test]
fn forkio_creates_child_world_and_shares_only_stm() {
    use crate::program::WorldConfig;

    let src = r#"main = do {
        t <- atomically (newTVar 0.0);
        forkIO (do {
            write (Just "child-console") stdout;
            atomically (writeTVar t 42.0);
            s <- fromList ("x" : []);
            r <- read s;
            case r of { Nothing -> return (); Just _ -> return () }
        });
        x <- atomically (readTVar t);
        write (Just (show (x :: Double))) stdout;
        return ()
    };"#;
    let mut runner = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile forkIO program");
    runner.run().expect("run forkIO program");
    assert_eq!(
        runner.stdout(),
        ["42.0"],
        "parent observes the child's STM commit and not the child's console copy"
    );
    assert_eq!(
        runner.vm().world.streams.len(),
        3,
        "a stream created in the child world must not enter the parent stream table"
    );
}
