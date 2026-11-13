//! `orElse`: the STM choice operator, checked against GHC 9.10.3's measured
//! behaviour.
//!
//! GHC: `orElse :: STM a -> STM a -> STM a`. The first branch runs; if it
//! reaches `retry`, the second runs instead. The retried branch's WRITES are
//! discarded, its READS are kept (that is how a transaction knows what it was
//! waiting on), and the second branch's writes commit normally.
//!
//! # The shape bug this settled
//!
//! `orElse` is an STM EFFECT, so like every STM effect it must yield a VALUE and
//! let the shared tail wrap it in `Tuple2(next_state, value)`. It originally
//! returned the branch's PAIR straight through, so the tail wrapped a pair inside
//! another pair and `atomically` read the wrong field — `orElse (return 3.0) …`
//! failed with "thunk body produced no result" while the retry path happened to
//! work.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn out(src: &str) -> Vec<String> {
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("run");
    runner.stdout().to_vec()
}

/// The first branch wins when it does not retry.
#[test]
fn the_first_branch_wins_when_it_succeeds() {
    assert_eq!(
        out(
            r#"main = do { v <- atomically (orElse (return 3.0) (return 7.0));
                          write (Just (show (v :: Double))) stdout; return () };"#
        ),
        vec!["3.0".to_string()]
    );
}

/// The second branch runs when the first retries.
#[test]
fn the_second_branch_runs_when_the_first_retries() {
    assert_eq!(
        out(r#"main = do { v <- atomically (orElse retry (return 7.0));
                          write (Just (show (v :: Double))) stdout; return () };"#),
        vec!["7.0".to_string()],
        "GHC: `orElse retry m` is `m`"
    );
}

/// A write made by a RETRIED branch is rolled back.
///
/// GHC, measured: `atomically $ orElse (writeTVar t 42 >> retry) (return ())`
/// leaves `t` at its previous value.
#[test]
fn a_retried_branch_leaves_no_write() {
    assert_eq!(
        out(r#"main = do {
                 t <- atomically (newTVar 0.0);
                 v <- atomically (orElse (do { writeTVar t 42.0; retry }) (return 1.0));
                 w <- atomically (readTVar t);
                 write (Just (show (w :: Double))) stdout;
                 return ()
               };"#),
        vec!["0.0".to_string()],
        "the retried branch's write must not reach the store"
    );
}

/// A write made by the SECOND branch commits.
#[test]
fn the_second_branch_write_commits() {
    assert_eq!(
        out(r#"main = do {
                 t <- atomically (newTVar 0.0);
                 v <- atomically (orElse (do { writeTVar t 9.0; retry }) (do { writeTVar t 5.0; return 1.0 }));
                 w <- atomically (readTVar t);
                 write (Just (show (w :: Double))) stdout;
                 return ()
               };"#),
        vec!["5.0".to_string()],
        "the chosen branch's write is the one that lands"
    );
}
