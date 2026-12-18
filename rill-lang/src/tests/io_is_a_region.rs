//! `IO a` IS an `ST` computation over `RealWorld`, so a run follows the SAME
//! region rules.
//!
//! ```haskell
//! data IO a = IO { unIO: World   -> Tuple2 World   a }
//! data ST s a = ST { unST: STState -> Tuple2 STState a }
//! ```
//!
//! One shape, one set of rules: entering a computation enters a REGION, and
//! everything it allocates belongs to that region and is released when it exits.
//!
//! measured before this: `run_main_io` applied `unIO` with NO region at all, so
//! an IO action's allocations were scoped to nothing. `fromList` … `readAll` in
//! one `do` block already failed with "`readAll` applied to a non-input stream",
//! because the stream was never owned by anything.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::ffi::ForeignRegistry;
use crate::program_runner::ProgramRunner;

/// Run `src` and report `(stdout, (next_region, open_regions))`.
fn run(src: &str) -> (Vec<String>, (u32, usize)) {
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("run");
    (runner.stdout().to_vec(), runner.region_counters())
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
        r#"main = do { x <- fromList ("a" : []); l <- readAll x; write (Just "b") stdout; return () };"#,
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
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        r#"main = do { write (Just "x") stdout; return () };"#,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("first run");
    let (after_first, open_first) = runner.region_counters();
    runner.run().expect("second run");
    let (after_second, open_second) = runner.region_counters();
    assert_eq!(after_first, 1, "one region after the first run");
    assert_eq!(after_second, 2, "a second run enters a second region");
    assert_eq!((open_first, open_second), (0, 0), "no region is left open");
}

/// `IO` IS `ST RealWorld`, so a run obeys ST's isolation rule exactly:
/// **nothing crosses the region boundary except the explicitly returned
/// result.** `runST :: (forall s. ST s a) -> a` returns `a`; `main :: IO t`
/// returns `t`. Everything else the region allocated dies with it.
///
/// This test pins BOTH halves, because either one alone is a defect:
///
///   * the returned payload (and its whole subtree) MUST survive — that is what
///     `ST` returns, and discarding it is what `run_main_io` used to do (it
///     `force`d the payload and dropped it, so a host could never see
///     `main = do { …; return samples }`'s `samples`);
///   * NOTHING ELSE may survive — a value the region allocated and nobody
///     returned must be reclaimed when the region closes.
///
/// Measured shapes (arena live after `run()`, `open_regions == 0`):
///
///   payload `()`                     → 15   (14 world slots + 1 unit)
///   payload `Double`                 → 15   (14 world slots + 1 scalar)
///   payload `Array Int Double` (3)   → 23   (14 world slots + 9 payload subtree)
///
/// The constant 14 is the world itself: three dictionaries, the console
/// `String`, the `write` callable and its environment, and the terminal
/// `unIO` record. It is identical for every program, so subtracting it leaves
/// exactly the returned result.
///
/// A previous version of this test asserted `live == baseline` for every
/// payload, which encoded the OLD defect (the payload was thrown away) as if it
/// were the contract.
#[test]
fn only_the_returned_result_crosses_the_region_boundary() {
    /// Reachable-slot count of the retained result: the returned value and
    /// everything it owns.
    fn result_subtree(world: &crate::vm::Vm<f32, 256>) -> usize {
        use crate::arena::Value32 as Value;
        let Some(root) = world.io_result() else {
            return 0;
        };
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![root];
        while let Some(r) = stack.pop() {
            if !seen.insert(r) {
                continue;
            }
            match world.arena().get(r) {
                Some(Value::Sum(_, fs)) | Some(Value::Set { elems: fs }) => {
                    stack.extend(fs.iter().copied());
                }
                Some(Value::Sum(_, ps)) => stack.extend(ps.iter().copied()),
                Some(Value::Array { bounds, elems }) => {
                    stack.push(*bounds);
                    stack.extend(elems.iter().copied());
                }
                Some(Value::Cons(h, t)) => {
                    stack.push(*h);
                    stack.push(*t);
                }
                Some(Value::Callable { env, arg, cell, .. }) => {
                    stack.push(*env);
                    if let Some(a) = arg {
                        stack.push(*a);
                    }
                    if let Some(c) = cell {
                        stack.push(*c);
                    }
                }
                Some(Value::ThunkCell(crate::arena::ThunkState::Forced(r))) => stack.push(*r),
                Some(Value::Map { pairs }) => {
                    for (k, v) in pairs.clone() {
                        stack.push(k);
                        stack.push(v);
                    }
                }
                _ => {}
            }
        }
        seen.len()
    }

    fn live_after_with_dicts(src: &str) -> (usize, usize, usize) {
        let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
            src,
            crate::WorldConfig {
                ffi: Some(ForeignRegistry::new()),
                ..Default::default()
            },
        )
        .expect("compile");
        runner.run().expect("run");
        let (_, open) = runner.region_counters();
        let subtree = result_subtree(runner.vm());
        (runner.arena().live(), open, subtree)
    }

    // The world's own occupancy, measured on a payload that owns one slot.
    let (baseline, baseline_open, baseline_subtree) =
        live_after_with_dicts(r#"main = do { write (Just "a") stdout; return () };"#);
    assert_eq!(baseline_open, 0, "the baseline run closes its region");
    assert_eq!(baseline_subtree, 1, "the unit payload is one slot");
    let world_slots = baseline - baseline_subtree;

    for src in [
        r#"main = do { write (Just "a") stdout; return (42.5 :: Double) };"#,
        // `listArray` is `Data.Array`'s (§14), so the probe imports it. The
        // MEASUREMENT is about region occupancy, not about reachability, so
        // naming the module must not change what is counted.
        r#"import Data.Array
           main = do { write (Just "a") stdout; return (listArray ((0, 2)) [1.0,2.0,3.0]) };"#,
        r#"main = do { write (Just "a") stdout; return [1.0,2.0,3.0] };"#,
        r#"main = do { write (Just "a") stdout; return (concatMap (\x -> x : []) [1.0,2.0]) };"#,
    ] {
        let (live, open, subtree) = live_after_with_dicts(src);
        assert_eq!(open, 0, "`{src}`: the run must close its region");
        // HALF 1: the returned result crossed the boundary, with its whole
        // subtree — it is what the region RETURNS.
        assert!(
            subtree >= 1,
            "`{src}`: the returned payload must survive the region close, \
             got {subtree} reachable slot(s)"
        );
        // HALF 2: nothing BEYOND the result and the world survived.
        //
        // A dictionary is a COMPILE-TIME table now, so no program occupies an
        // arena slot for one and the expected occupancy needs no per-program
        // adjustment.
        let expected = world_slots + subtree;
        assert_eq!(
            live, expected,
            "`{src}`: {live} slots are live but only {world_slots} (world) + \
             {subtree} (returned result) are accounted for — something \
             allocated inside the region came out that was never returned"
        );
    }
}

/// A stream created in one run does NOT leak into the next: the region that
/// owned it is gone, so the next run starts clean.
#[test]
fn a_stream_does_not_survive_its_run() {
    let mut runner: ProgramRunner<f32, 256> =
        ProgramRunner::from_source(
            r#"main = do { x <- fromList ("a" : []); l <- readAll x; write (Just "ok") stdout; return () };"#,
            crate::WorldConfig {
                ffi: Some(ForeignRegistry::new()),
                ..Default::default()
            },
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
