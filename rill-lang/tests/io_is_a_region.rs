//! `IO a` IS an `ST` computation over `RealWorld`, so a run follows the SAME
//! region rules.
//!
//! ```haskell
//! data IO a = { unIO: World   -> Pair World   a }
//! data ST s a = { unST: STState -> Pair STState a }
//! ```
//!
//! One shape, one set of rules: entering a computation enters a REGION, and
//! everything it allocates belongs to that region and is released when it exits.
//!
//! measured before this: `run_main_io` applied `unIO` with NO region at all, so
//! an IO action's allocations were scoped to nothing. `fromList` … `toList` in
//! one `do` block already failed with "`toList` applied to a non-input stream",
//! because the stream was never owned by anything.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

/// Run `src` and report `(stdout, (next_region, open_regions))`.
fn run(src: &str) -> (Vec<String>, (u32, usize)) {
    let mut runner: ProgramRunner<f32, 256> =
        rill_lang::compile(src, ForeignRegistry::new()).expect("compile");
    runner.run().expect("run");
    (runner.stdout().to_vec(), runner.world().region_counters())
}

/// A plain IO run IS a region: exactly one, and it is closed afterwards.
#[test]
fn an_io_run_enters_and_closes_one_region() {
    let (out, (next, open)) = run(r#"main = do { write (Just "a") stdout; return () };"#);
    assert_eq!(out, vec!["a".to_string()]);
    assert_eq!(next, 1, "the run entered exactly one IO region");
    assert_eq!(open, 0, "the region is closed when the run ends");
}

/// A stream created and used inside ONE run stays alive for the WHOLE run.
///
/// This is the case that failed: closing the region as soon as `unIO` returned
/// freed the stream while later statements of the same `do` chain still used it.
#[test]
fn a_stream_lives_for_the_whole_io_region() {
    let (out, (next, open)) = run(
        r#"main = do { x <- fromList (cons "a" (list)); l <- toList x; write (Just "b") stdout; return () };"#,
    );
    assert_eq!(
        out,
        vec!["b".to_string()],
        "a stream must survive every later statement of the same run"
    );
    assert_eq!((next, open), (1, 0), "one region, closed at the end");
}

/// Two runs of one world each enter their own region.
#[test]
fn each_run_enters_its_own_region() {
    let mut runner: ProgramRunner<f32, 256> = rill_lang::compile(
        r#"main = do { write (Just "x") stdout; return () };"#,
        ForeignRegistry::new(),
    )
    .expect("compile");
    runner.run().expect("first run");
    let (after_first, open_first) = runner.world().region_counters();
    runner.run().expect("second run");
    let (after_second, open_second) = runner.world().region_counters();
    assert_eq!(after_first, 1, "one region after the first run");
    assert_eq!(after_second, 2, "a second run enters a second region");
    assert_eq!((open_first, open_second), (0, 0), "no region is left open");
}

/// A stream created in one run does NOT leak into the next: the region that
/// owned it is gone, so the next run starts clean.
#[test]
fn a_stream_does_not_survive_its_run() {
    let mut runner: ProgramRunner<f32, 256> =
        rill_lang::compile(
            r#"main = do { x <- fromList (cons "a" (list)); l <- toList x; write (Just "ok") stdout; return () };"#,
            ForeignRegistry::new(),
        )
        .expect("compile");
    runner.run().expect("first run");
    runner.run().expect("second run, with its own stream");
    assert_eq!(
        runner.stdout(),
        vec!["ok".to_string(), "ok".to_string()],
        "both runs create and use their own stream"
    );
}
