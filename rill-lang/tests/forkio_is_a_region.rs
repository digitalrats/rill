//! `forkIO`: a thread is a REGION, not a world.
//!
//! GHC: `forkIO :: IO () -> IO ThreadId`. The thread id is not modelled yet, so
//! this yields `IO ()`.
//!
//! # Why a region and not a world
//!
//! `IO a` is `{ unIO: World -> Tuple2 World a }`, the same shape as `ST s a`. A
//! `WorldState` holds one arena, one page pool and `Rc`-counted instances, so it
//! is not `Send` and cannot be moved to another thread. A region CAN be entered
//! and left on the same world, which is exactly what a fork needs here: the
//! action runs in the world that forked it, in a region of its own.
//!
//! # Why the fork outlives its parent region
//!
//! `forkIO` takes its OWN claim on the action (`copy_owned`) and queues it. The
//! region that forked releases ITS claim when it exits; the queue's claim keeps
//! the action alive for the drain. A fork that only borrowed its parent's
//! reference would be freed before it ever ran.
//!
//! # Ordering
//!
//! Forks run FIFO after `main` completes, and a fork may fork again (drained to
//! exhaustion). A real scheduler promises no order; this is deterministic so a
//! program — and a test — can rely on it.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn run(src: &str) -> (Vec<String>, (u32, usize)) {
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("run");
    (runner.stdout().to_vec(), runner.world().region_counters())
}

/// The forked action RUNS — after `main`, not before it.
#[test]
fn a_forked_action_runs_after_main() {
    let (out, _) = run(
        r#"main = do { forkIO (write (Just "fork") stdout); write (Just "main") stdout; return () };"#,
    );
    assert_eq!(
        out,
        vec!["main".to_string(), "fork".to_string()],
        "`forkIO` returns immediately, so the body's own write comes first"
    );
}

/// A fork is its own REGION: one region for `main`, one for the fork, none left
/// open.
#[test]
fn a_fork_gets_its_own_region() {
    let (_, (next, open)) = run(r#"main = do { forkIO (write (Just "x") stdout); return () };"#);
    assert_eq!(next, 2, "`main` and its fork are two regions");
    assert_eq!(open, 0, "both regions are closed by the end of the run");
}

/// Several forks, and a fork that forks, all run.
#[test]
fn forks_are_drained_to_exhaustion() {
    let (out, (next, open)) = run(
        r#"main = do { forkIO (write (Just "a") stdout); forkIO (forkIO (write (Just "b") stdout)); return () };"#,
    );
    assert_eq!(
        out.len(),
        2,
        "both the fork and its nested fork ran: {out:?}"
    );
    assert!(out.contains(&"a".to_string()));
    assert!(out.contains(&"b".to_string()));
    assert_eq!((next, open), (4, 0), "main + 3 regions, all closed");
}

/// A fork keeps the value it captured even though the region that produced it
/// has already exited.
#[test]
fn a_fork_keeps_what_it_captured() {
    // A LIBRARY module: `main` here is an ordinary probe binding, so the
    // `Main` entry contract (`main :: IO t`, Haskell 2010 §5.1) does not pin
    // the `do` block's monad before its own inference resolves it.
    let (out, _) = run(r#"module Test where
main = do {
             let v = runST (do { a <- newSTRef 42.0; readSTRef a });
             forkIO (write (Just (show (v :: Double))) stdout);
             return ()
           };"#);
    assert_eq!(
        out,
        vec!["42.0".to_string()],
        "the fork's claim keeps the captured value alive after its region exited"
    );
}

/// A world without a fork pays for nothing: one region, as before.
#[test]
fn no_fork_means_no_extra_region() {
    let (_, (next, open)) = run(r#"main = do { write (Just "x") stdout; return () };"#);
    assert_eq!((next, open), (1, 0));
}
