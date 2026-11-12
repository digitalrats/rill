//! ST monad: `runST` sugar. R3 keeps the check at the INFERENCE level — rank-N
//! application rejects a region result that escapes the phantom. The runtime
//! assertion (a value tick writing the erased region's value into a value
//! output) is DEFERRED to Task B4, which unifies the Signal/Value tracks; today
//! a value-typed `runST` body infers at `Rate::Signal` and the value-output
//! path is not the R3 concern.

use rill_lang::lexer::tokenize;
use rill_lang::mode::Mode;
use rill_lang::parser::parse;
use rill_lang::types::infer::infer_module;

#[test]
fn runst_region_compiles_ok() {
    // The argument must be an `ST s a` ACTION: GHC 9.10.3 rejects
    // `runST (1.0 :: Double)` with "Couldn't match expected type 'ST s a0'
    // with actual type 'Double'". The former expectation here (`runST (1.0)`
    // compiles) was a rill-extension that has been removed, so the test now
    // pins the conformant program instead.
    // A LIBRARY module: `main = runST …` is an ordinary probe binding here.
    // A headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // region rule these cases pin.
    let src = r"{-# MODE complete #-}
module Test where
main = runST (do { r <- newSTRef 1.0; readSTRef r });";
    let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
    let r = infer_module(&p, Mode::Complete);
    assert!(
        r.is_ok(),
        "runST over an ST action must compile: {:?}",
        r.err(),
    );
    // ... and a non-`ST` body is rejected, as GHC rejects it.
    let bad = r"{-# MODE complete #-}
module Test where
main = runST (1.0);";
    let bp = parse(&tokenize(bad).unwrap(), bad.as_bytes()).unwrap();
    assert!(
        infer_module(&bp, Mode::Complete).is_err(),
        "`runST` of a non-ST value must be a type error (GHC: Couldn't match 'ST s a0' with 'Double')"
    );
}

#[test]
fn runst_region_rejects_escaping_phantom() {
    // A result whose type mentions `s` must NOT escape the region:
    // check-escaping rejects it at compile time.
    let src = r"{-# MODE complete #-}
module Test where
main = runST ((s));";
    let p = tokenize(src).unwrap();
    let prog = parse(&p, src.as_bytes()).unwrap();
    let r = infer_module(&prog, Mode::Complete);
    assert!(r.is_err(), "ST result must not escape the runST region");
}
