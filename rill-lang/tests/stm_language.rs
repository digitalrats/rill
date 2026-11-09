//! STM as the LANGUAGE sees it: `atomically`, `retry`, `TVar` operations.
//!
//! Each behaviour is pinned against GHC 9.10.3, whose signatures are
//! `atomically :: STM a -> IO a`, `newTVar :: a -> STM (TVar a)`,
//! `readTVar :: TVar a -> STM a`, `writeTVar :: TVar a -> a -> STM ()`,
//! `retry :: STM a`.
//!
//! Note what `newTVar` is NOT: an IO action. In GHC the IO form is `newTVarIO`,
//! a separate function; `newTVar` runs inside `atomically`. That is why every
//! program here creates its `TVar` inside the transaction.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn run(src: &str) -> Result<Vec<String>, String> {
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .map_err(|e| format!("{e:?}"))?;
    runner.run().map_err(|e| format!("{e:?}"))?;
    Ok(runner.stdout().to_vec())
}

/// `newTVar v >> readTVar` is `v`.
#[test]
fn a_fresh_variable_reads_back_its_initial_value() {
    assert_eq!(
        run(
            r#"main = do { v <- atomically (do { t <- newTVar 5.0; readTVar t });
                          write (Just (show (v :: Double))) stdout; return () };"#
        ),
        Ok(vec!["5.0".into()])
    );
}

/// A transaction sees its OWN write: `writeTVar t 42 >> readTVar t` is `42`.
///
/// Measured on GHC 9.10.3. Without a pending-write shadow the read would answer
/// with the value from before the write (`1.0`), which is what this originally
/// did.
#[test]
fn a_transaction_sees_its_own_write() {
    assert_eq!(
        run(
            r#"main = do { v <- atomically (do { t <- newTVar 1.0; writeTVar t 42.0; readTVar t });
                          write (Just (show (v :: Double))) stdout; return () };"#
        ),
        Ok(vec!["42.0".into()]),
        "the read must observe the transaction's own pending write"
    );
}

/// A committed write is visible to a LATER transaction.
#[test]
fn a_commit_is_visible_to_the_next_transaction() {
    assert_eq!(
        run(r#"main = do { t <- atomically (newTVar 9.0);
                          v <- atomically (readTVar t);
                          write (Just (show (v :: Double))) stdout; return () };"#),
        Ok(vec!["9.0".into()]),
        "a handle that escapes its transaction still names the shared variable"
    );
}

/// `writeTVar` inside one transaction is visible to the next one.
#[test]
fn a_write_crosses_transactions_once_committed() {
    assert_eq!(
        run(r#"main = do { t <- atomically (newTVar 1.0);
                          atomically (do { writeTVar t 42.0; return 0.0 });
                          v <- atomically (readTVar t);
                          write (Just (show (v :: Double))) stdout; return () };"#),
        Ok(vec!["42.0".into()]),
        "the commit of the first transaction is what the second observes"
    );
}

/// `retry` abandons the attempt, so a value produced AFTER it never becomes the
/// transaction's result.
///
/// GHC: `retry >> m` never runs `m`, measured for three spellings. An attempt
/// that can never succeed is reported rather than hung.
#[test]
fn retry_abandons_the_attempt() {
    let out = run(
        r#"main = do { v <- atomically (do { x <- retry; return 7.0 });
                      write (Just (show (v :: Double))) stdout; return () };"#,
    );
    let err = out.expect_err("a never-satisfiable `retry` must fail, not hang");
    assert!(
        err.contains("retry"),
        "the failure must name the retry, got: {err}"
    );
}
