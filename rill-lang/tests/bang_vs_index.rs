//! `(!)` is the array accessor and `index` the `Ix` offset method: two names,
//! two signatures, never one dispatching on its first argument.
//!
//! GHC's Prelude has both:
//!
//! ```haskell
//! (!)   :: Ix i => Array i e -> i -> e      -- element
//! index :: Ix a => (a, a) -> a -> Int       -- offset
//! ```
//!
//! While `index` did DOUBLE DUTY, dispatch had to GUESS from the first
//! argument's type; an array whose type still carried variables (`Array i e`
//! before `i`/`e` are solved) let the guess bind the element type to the index
//! type, reporting `no instance of Ix for type Double`. Splitting the names
//! makes each one's role structural. The 2-D case with a literal index is the
//! shape that exposed the guessing — it is the regression this file pins.
//!
//! Programs run through the `IO` surface (`main : IO ()`), the shape in which
//! the accessor's element type is written to stdout.

use rill_lang::ffi::ForeignRegistry;
use rill_lang::{compile, run_on_stack};

/// Compile and run `src`, returning the concatenated captured stdout.
///
/// The `IO` interpreter nests one `bind` per statement, so the work runs on a
/// grown stack (see [`rill_lang::run_on_stack`]).
fn run(src: &str) -> String {
    // The array surface lives in `Data.Array` (Haskell 2010 Part II, chapter 14),
    // so every source here writes the import a program writes. A headerless
    // source IS `Main` (§5.1) and its impdecls precede the topdecls.
    let src = format!("import Data.Array; {src}");
    run_on_stack(16 << 20, move || {
        let mut r = rill_lang::ProgramRunner::<f32, 256>::from_source(
            &src,
            rill_lang::WorldConfig {
                ffi: Some(ForeignRegistry::new()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
        r.run()
            .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
        r.stdout().concat()
    })
}

/// Compile `src`, expecting a TYPE error, and return its rendered message.
fn compile_err(src: &str) -> String {
    let src = format!("import Data.Array; {src}");
    run_on_stack(16 << 20, move || {
        match compile(&src, rill_lang::mode::Mode::Complete) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected a compile error, got a successful compile:\n{src}"),
        }
    })
}

// ---------------------------------------------------------------------------
// 1. The two names, one role each.
// ---------------------------------------------------------------------------

#[test]
fn bang_is_the_array_accessor() {
    // `a ! 1` is the ELEMENT at offset 1, not an `Ix` offset.
    assert_eq!(
        run("a = listArray ((0, 2)) [10.0, 20.0, 30.0];\n\
             main = do { write (Just (show ((a ! 1) :: Double))) stdout; return () };"),
        "20.0"
    );
}

#[test]
fn index_is_the_offset_method() {
    // GHC: `index (0,2) 1` is 1 and `index (5,9) 7` is 2 — OFFSETS, so the
    // second proves it is not an element lookup.
    assert_eq!(
        run("main = do { write (Just (show ((index ((0, 2)) 1) :: Int))) stdout; return () };"),
        "1"
    );
    assert_eq!(
        run("main = do { write (Just (show ((index ((5, 9)) 7) :: Int))) stdout; return () };"),
        "2"
    );
}

#[test]
fn a_literal_index_does_not_collapse_the_array_parameters() {
    // The regression Task 7 hit: an unsolved `Array i e` let the element type
    // bind to the index type. A 2-D array with a literal index is the shape
    // that exposed it — the element is a Double and the index a `Tuple2 Int Int`.
    assert_eq!(
        run("a = listArray (((0, 0), (1, 1))) [1.0, 2.0, 3.0, 4.0];\n\
             main = do { write (Just (show ((a ! (1, 0)) :: Double))) stdout; return () };"),
        "3.0"
    );
}

#[test]
fn a_numeric_bang_is_not_an_index() {
    // `!` has ONE meaning now: a non-array first argument is a TYPE error, not
    // a silent `index` call that would answer an offset. "type error" alone
    // would be vacuous (every diagnostic starts that way), so the assertion
    // demands the `Ix`/unification evidence AND that no value came out.
    let err = compile_err("main = (1 :: Int) ! 2;");
    assert!(
        err.contains("Ix") || err.contains("cannot unify"),
        "a non-array `!` must fail on the array/unification evidence, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// 2. `!` is ONE function: infix, prefix and section spellings are the same.
// ---------------------------------------------------------------------------

#[test]
fn prefix_bang_is_the_same_function_as_infix_bang() {
    // System FC: `a ! i` IS `(!) a i` — no operator node.
    for src in [
        "a = listArray ((0, 2)) [10.0, 20.0, 30.0];\n\
         main = do { write (Just (show ((a ! 1) :: Double))) stdout; return () };",
        "a = listArray ((0, 2)) [10.0, 20.0, 30.0];\n\
         main = do { write (Just (show (((!) a 1) :: Double))) stdout; return () };",
    ] {
        assert_eq!(run(src), "20.0", "source:\n{src}");
    }
}

#[test]
fn a_bang_section_reads_the_same_cell() {
    // `(! 1)` is `\x -> x ! 1` (Haskell 2010 §3.5), the same function again.
    assert_eq!(
        run("a = listArray ((0, 2)) [10.0, 20.0, 30.0];\n\
             at1 = (! 1);\n\
             main = do { write (Just (show ((at1 a) :: Double))) stdout; return () };"),
        "20.0"
    );
}

// ---------------------------------------------------------------------------
// 2b. A mention is a call-site demand only when the site really solves it.
// ---------------------------------------------------------------------------

#[test]
fn a_self_solving_constrained_definition_is_usable_as_a_value() {
    // `listArray`'s bounds are concrete, so the body solves its own class
    // variable; taking a reference to it needs no call site. GHC: legal
    // Haskell 2010, and `length (snd (g 1.0 [2.0, 3.0]))` is `2`.
    assert_eq!(
        run("mk p xs = (p, elems (listArray ((0, 1)) xs));\ng = mk;\nmain = do { write (Just (show ((length (snd (g 1.0 [2.0, 3.0]))) :: Int))) stdout; return () };"),
        "2"
    );
}

#[test]
fn an_accessor_still_needs_its_call_site() {
    // GHC 9.10.3 generalizes `g = at` to `Ix i => Array i Double -> i -> Double`
    // and RUNS the program, printing 2.0 (measured with `-package array`).
    // rill now does the same: the class-constrained definition is dispatched
    // through its dictionary slot, so the bare reference no longer has to be
    // refused. The expectation below was flipped from a rejection to the value
    // GHC produces.
    assert_eq!(
        run("at a i = a ! i;\ng = at;\nmain = do { write (Just (show ((g (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1) :: Double))) stdout; return () };"),
        "2.0"
    );
}

// ---------------------------------------------------------------------------
// 3. The roles do not leak into each other.
// ---------------------------------------------------------------------------

#[test]
fn index_does_not_read_array_elements() {
    // `index` is the `Ix` METHOD only. Applied to an `Array`, which has no `Ix`
    // instance, it is a type error — it must not quietly become the accessor
    // (the double duty the split removed).
    //
    // GHC 9.10.3 reports this as a UNIFICATION mismatch, not an instance error:
    //
    //   Couldn't match expected type: (a0, a0)
    //                 with actual type: Array Int Int
    //     In the first argument of 'index'
    //
    // because `index :: Ix a => (a, a) -> a -> Int` demands a PAIR-shaped index
    // whatever `a` turns out to be. Asserting an `Ix` message here pinned rill's
    // older, divergent wording.
    let err = compile_err("main = index (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1;");
    assert!(
        err.contains("Array") && err.contains("(a, a)"),
        "`index` on an `Array` must fail as a pair-vs-Array mismatch in the \
         REPORT's own spelling — GHC 9.10.3 says `Couldn't match expected type \
         (a0, a0) with actual type Array i0 Double`, so the pair is written \
         `(a, a)`, not `Tuple2` — got: {err}"
    );
}
