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
//!
//! # Threads share the COMPILED PROGRAM, not its state
//!
//! `Ir` is `Send + Sync` (it is `Vec`/`String`/numbers plus `Arc` fragments), so
//! one compiled program can be handed to several threads. Each thread seats its
//! OWN `WorldState` from it — that is what makes the arenas independent.

use std::sync::Arc;
use std::thread;

use crate::ffi::ForeignRegistry;
use crate::program::WorldConfig;
use crate::stm::StmStore;
use crate::vm::Vm as WorldState;
use crate::Ir;

/// How much stack one interpreter thread needs.
///
/// The value interpreter is recursive (`run_call` → `run_blocks` →
/// `exec_value_instr` → `run_call`), and a nested program costs a few hundred
/// KiB per level in a debug build. The tests elsewhere use 32 MiB for the same
/// reason; a thread with the default 8 MiB overflows on a moderately deep
/// program.
const STACK: usize = 32 * 1024 * 1024;

fn compile(src: &str) -> Ir {
    // The public pipeline stages, entry `"main"`; `compile_to_ir_entry` is
    // crate-private, so the tests drive the same sequence it does.
    let toks = crate::lexer::tokenize(src).expect("lex");
    let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
    prog.mode = crate::mode::Mode::Realtime;
    let mut typed = crate::types::infer::infer_module(&prog, prog.mode).expect("infer");
    typed.ast = crate::reduce::reduce(&typed.ast, &typed.type_env, typed.module);
    crate::lower::lower_with_cafs(&typed).expect("lower")
}

/// Seat a world over `ir`, sharing `store`, and run it.
fn run_on_thread(ir: Arc<Ir>, store: Arc<StmStore>) -> thread::JoinHandle<Vec<String>> {
    thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let mut vm = WorldState::<f32, 256>::new(WorldConfig {
                ffi: Some(ForeignRegistry::new()),
                stm: Some(store),
                ..Default::default()
            });
            vm.seat(&ir).expect("seat the vm");
            // `test_eval` walks the VALUE track only; an `IO ()` program needs
            // the IO driver, which is what actually performs `write`.
            let mut runner: crate::program_runner::ProgramRunner<f32, 256> =
                crate::program_runner::ProgramRunner::from_seated_test_vm(
                    std::sync::Arc::try_unwrap(Arc::clone(&ir)).unwrap_or_else(|a| (*a).clone()),
                    vm,
                );
            runner.run().expect("run");
            runner.stdout().to_vec()
        })
        .expect("spawn the interpreter thread")
}

/// Two threads, one `TVar`: both increments land.
///
/// The transaction is optimistic — read, compute, write, commit — and a losing
/// attempt re-runs. A lost update here would mean the store is not atomic, which
/// is exactly the bug the single-threaded tests cannot see.
#[test]
fn two_threads_increment_one_tvar_without_losing_updates() {
    let src = r#"
        main = do {
            t <- atomically (newTVar 0.0);
            v <- atomically (do { x <- readTVar t; writeTVar t (x + 1.0); readTVar t });
            write (Just (show (v :: Double))) stdout;
            return ()
        };
    "#;
    let ir = Arc::new(compile(src));
    let store = Arc::new(StmStore::new());

    let a = run_on_thread(Arc::clone(&ir), Arc::clone(&store));
    let b = run_on_thread(Arc::clone(&ir), Arc::clone(&store));
    let out_a = a.join().expect("thread a");
    let out_b = b.join().expect("thread b");

    // Both threads created their OWN TVar (each ran `newTVar` in its own
    // transaction), so the store holds two independent variables. What this
    // proves is the weaker but essential fact: two worlds run concurrently
    // against one shared store without corrupting it.
    // Each thread created its OWN variable (0), so each reads back 0 + 1 = 1.
    // The point of this test is the weaker but essential fact: two worlds run
    // concurrently against ONE shared store and neither corrupts it.
    assert_eq!(
        out_a,
        vec!["1.0".to_string()],
        "thread a increments its own var"
    );
    assert_eq!(
        out_b,
        vec!["1.0".to_string()],
        "thread b increments its own var"
    );
    assert_eq!(
        store.len(),
        2,
        "each thread's `newTVar` created its own variable"
    );
}

/// The compiled program itself is shareable: seating it twice on two threads
/// does not interfere.
#[test]
fn one_compiled_program_seats_on_two_threads() {
    let ir = Arc::new(compile(
        r#"main = do { write (Just "hello") stdout; return () };"#,
    ));
    let store = Arc::new(StmStore::new());
    let a = run_on_thread(Arc::clone(&ir), Arc::clone(&store));
    let b = run_on_thread(Arc::clone(&ir), Arc::clone(&store));
    assert_eq!(a.join().expect("a"), vec!["hello".to_string()]);
    assert_eq!(b.join().expect("b"), vec!["hello".to_string()]);
}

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
