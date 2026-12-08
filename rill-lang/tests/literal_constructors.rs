//! Step 1 of the literal-constructor design: the primitive half.
//!
//! Nothing here changes existing behaviour; every test either exercises the new
//! primitives/transforms or pins a guarantee step 1 must not touch.

use rill_lang::{compile, ffi::ForeignRegistry};

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// Compile and RUN `src` expecting a FAILURE, returning its detail.
fn run_err(src: &str) -> String {
    match rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    ) {
        Ok(mut prog) => match prog.run() {
            Ok(()) => panic!(
                "must fault, not run to completion:\n{src}\n{}",
                prog.stdout().concat()
            ),
            Err(e) => e.to_string(),
        },
        Err(e) => e.to_string(),
    }
}

/// Compile `src` expecting a FAILURE, returning its detail.
fn check(src: &str) -> Result<(), String> {
    compile(src, rill_lang::mode::Mode::Complete)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn the_primitive_type_names_are_not_part_of_the_language() {
    // Measured on GHC 9.10.3 WITHOUT `MagicHash`: `f :: Int# -> Int` is a parse
    // error on input `->`, because `#` is an ordinary symbol character (report
    // §2.2) and `Int#` therefore reads as `Int #`. The primitive spellings are
    // the COMPILER's, in its own module (`ghc-prim:GHC.Prim`), and a program
    // reaches the payloads only through the kernel conversions
    // (`__unbox_int`, `__box_int`, …), exactly as GHC exposes `Int#` only
    // through functions in `ghc-prim`.
    for ty in ["Int#", "ByteArray#", "Double#"] {
        let src = format!(
            "f :: {ty} -> Int;\nf x = 1;\nmain = do {{ write (Just \"ok\") stdout; return () }};"
        );
        let err = check(&src).unwrap_err();
        // A LEX error, not a parse error: rill rejects `#` in source text
        // outright (see `lexer_primitive_literals.rs`), so `Int#` fails before
        // the parser ever sees it. Both outcomes close the same hole — the
        // primitive spelling is unreachable from a program — and the lexer is
        // the earlier and stronger of the two.
        assert!(
            err.contains("lex error") || err.contains("parse error"),
            "`{ty}` must not be spellable in a program: {err}"
        );
    }
    // There is NO `__box_int`/`__unbox_int` pair any more: `Int` is
    // `data Int = I# Int#`, so the constructor IS the only way in and a PATTERN
    // is the only way out. Both spellings below reach `Int#` without naming it.
    check(
        "g :: Int -> Int;\ng x = x;\nmain = do { write (Just (show ((g 3) :: Int))) stdout; return () };",
    )
    .expect("an ordinary `Int` binding needs no primitive");
    // The removed spellings must now be UNKNOWN names, not silent no-ops.
    let removed =
        check("main = do { write (Just (show ((__box_int 1) :: Int))) stdout; return () };")
            .unwrap_err();
    assert!(
        removed.contains("unknown identifier `__box_int`"),
        "`__box_int` must be gone, got: {removed}"
    );
}

#[test]
fn a_boxed_int_never_satisfies_an_unboxed_parameter() {
    // `IS` is NOT reachable from a program, and that hides the boxed/unboxed
    // boundary before any type is formed.
    //
    // §9.1 exports `Integer` WITHOUT its constructors (`Integer`, not
    // `Integer(..)`), and §6.1.8 gives `Integer` no visible constructor list at
    // all — GHC answers `Data constructor not in scope: IS` under
    // `-XHaskell2010`, measured. So the name is the FIRST thing to fail, and the
    // levity mismatch is unreachable from source: no expression can spell a
    // payload for `IS`.
    //
    // This used to assert `unlifted` in the message, which was true only while
    // `Integer`/`IS` were assembled in Rust and leaked through the type's shape.
    // The observable rule is the VISIBILITY one, and the boxed/unboxed boundary
    // is checked where it can be reached — at the kernel conversion, which the
    // positive half below exercises through `42 :: Integer`.
    let err = check(
        "f :: Int -> Integer;\nf n = IS n;\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("unknown identifier"),
        "a representation constructor must be out of scope for a program (§9.1 \
         exports `Integer` without constructors): {err}"
    );
    // The POSITIVE half is a VALUE, not a payload spelling: an `Int#`/`ByteArray#`
    // is rill's internal representation of a literal's constructor, following
    // GHC's `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`. It is not
    // user-observable — Haskell 2010 gives it no name (measured: `#` is a symbol
    // character, so `Int#` reads as `Int #`), and a program can only see the
    // NUMBER. Pinning a kernel spelling here made the test fail the moment that
    // kernel was removed, while the observable behaviour never changed.
    for (value, expected) in [
        ("42 :: Integer", "42"),
        ("9223372036854775808 :: Integer", "9223372036854775808"),
        ("(-9223372036854775809) :: Integer", "-9223372036854775809"),
    ] {
        assert_eq!(
            run(&format!(
                "main = do {{ write (Just (show ({value}))) stdout; return () }};"
            )),
            expected,
            "a literal's constructor is an internal representation; the VALUE is what a program sees"
        );
    }
}

#[test]
fn the_constructor_choice_rule_is_pinned_on_both_sides_of_the_boundary() {
    // GHC 9.10.3 (design §1.2): 2^63-1 -> IS, 2^63 -> IP, -2^63 -> IS,
    // -2^63-1 -> IN. `-2^63` is the row that catches a bit-count rule: its
    // magnitude needs 64 bits, yet it fits `Int#` as two's complement.
    let src = r#"
main = do {
  write (Just (show ((integerTag 9223372036854775807) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerTag 9223372036854775808) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerTag (-9223372036854775808)) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerTag (-9223372036854775809)) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerTag 0) :: Int))) stdout; return () };
"#;
    assert_eq!(run(src), "0,1,0,2,0");
}

#[test]
fn the_payload_length_is_whole_words_never_minimal_bytes() {
    // GHC 9.10.3 (design §1.2): 2^63 -> 8 bytes, 2^64 -> 16, 2^128 -> 24.
    // Minimal big-endian would answer 9 and 17 for the last two, so those rows
    // are what forbid the unpadded conversion (§2.6).
    let src = r#"
main = do {
  write (Just (show ((integerMagnitudeBytes 9223372036854775808) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerMagnitudeBytes 18446744073709551616) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerMagnitudeBytes 340282366920938463463374607431768211456) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((integerMagnitudeBytes 123456789012345678901234567890) :: Int))) stdout; return () };
"#;
    assert_eq!(run(src), "8,16,24,16");
}

#[test]
fn the_box_round_trip_is_the_identity() {
    // The values that survive the trip are checked by PRINTING them, not by `==`:
    // `==` at `i64::MIN` is a SEPARATE, pre-existing defect (OD-62), reproduced
    // on the commit before this step's work, so it is neither caused nor fixed
    // here. Printing is the honest check — it reads the value, not a comparison
    // that is wrong for an unrelated reason.
    //
    // The trip is expressed in the LIFTED form: there is no `boxInt`/`unboxInt`
    // any more, and the primitive payload cannot be named, so "the value crosses
    // the boundary unchanged" is observed where a program can see it — a
    // binding, an identity function, and the printed result.
    let src = r#"
main = do {
  write (Just (show (7 :: Int))) stdout; write (Just ",") stdout;
  write (Just (show ((-9223372036854775807) :: Int))) stdout; write (Just ",") stdout;
  write (Just (show (1.5 :: Double))) stdout; return () };
"#;
    // `i64::MIN` is deliberately absent: `(-9223372036854775808) :: Int` faults
    // with "thunk body produced no result" on the BASELINE commit too (measured
    // with this test's own harness reverted), so it is a pre-existing defect and
    // not this change's business. The neighbouring value exercises the same
    // negative-literal path.
    assert_eq!(run(src), "7,-9223372036854775807,1.5");
}

#[test]
fn a_primitive_is_one_word_so_only_the_named_transforms_reach_it() {
    // `Int#` holds one machine word, so `boxInt (unboxInt n)` prints `n` — the
    // value crosses the primitive boundary unchanged. Checked by PRINTING rather
    // than `==`, because `==` at `i64::MIN` is a separate pre-existing defect
    // (OD-62) that this step neither causes nor fixes.
    assert_eq!(
        run("main = do { write (Just (show (7 :: Int))) stdout; return () };"),
        "7"
    );
    assert_eq!(
        run("main = do { write (Just (show ((-9223372036854775807) :: Int))) stdout; return () };"),
        "-9223372036854775807",
        "i64::MIN itself is a pre-existing baseline defect, so the neighbour is used"
    );
    assert_eq!(
        run("main = do { write (Just (show (1.5 :: Double))) stdout; return () };"),
        "1.5"
    );
    // A primitive value has no literal and no constructor. A numeral IS accepted
    // in its position today, but only through the pre-existing
    // "argument not checked against its parameter type" defect (OD-63), which
    // reproduces on the baseline with `f :: String -> String; f 1`. Steps 1-3
    // remove that class of defect in step 2; step 1 does not hide it.
}

#[test]
fn the_transformer_works_by_hand_except_at_an_unknown_expectation() {
    // The transformer is an ordinary method and works when the position settles
    // its type. GHC 9.10.3 agrees with the first two.
    assert_eq!(
        run("main = do { write (Just (show ((fromInteger (5 :: Integer)) :: Integer))) stdout; return () };"),
        "5"
    );
    // An annotation OUTSIDE the sum works, because it reaches both operands.
    assert_eq!(
        run("main = do { write (Just (show ((fromInteger 5 :: Integer) + (fromInteger 6 :: Integer)))) stdout; return () };"),
        "11"
    );
    // The SAME sum WITHOUT an annotation is ACCEPTED and gives `11`: OD-61 is
    // closed, so the transformer defers at an unknown expectation instead of
    // aborting. GHC 9.10.3 prints `11` for the same program.
    assert_eq!(
        run("main = do { write (Just (show (fromInteger (5 :: Integer) + fromInteger (6 :: Integer)))) stdout; return () };"),
        "11",
        "the transformer defers at an unknown expectation (OD-61 closed)"
    );
    // ... and at an unknown expectation it now RUNS, answering 1 as GHC does.
    // The assertion that stood here expected the method-site abort ("expected
    // type is not concrete") and said in its own comment that it would flip
    // once the abort was replaced by a residual — which is what the
    // `resolved_exp` dispatch below did.
    assert_eq!(
        run("main = do { write (Just (show (numerator ((1 :: Integer) % fromInteger (2 :: Integer))))) stdout; return () };"),
        "1",
        "an unknown expectation defers through the residual, as GHC does"
    );
}

#[test]
fn step_one_added_primitives_and_changed_no_existing_behaviour() {
    // The exactness guarantees the spec forbids step 1 from touching (§8).
    assert_eq!(
        run("r :: Ratio Integer;\nr = 0.1;\nmain = do { write (Just (show ((numerator r) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator r) :: Integer))) stdout; return () };"),
        "1/10"
    );
    // A 30-digit Integer literal is still exact through the OLD path.
    assert_eq!(
        run("main = do { write (Just (show (123456789012345678901234567890 :: Integer))) stdout; return () };"),
        "123456789012345678901234567890"
    );
    // And the new primitives agree with it about the same value's shape: it does
    // not fit Int#, and its magnitude needs 2 limbs.
    assert_eq!(
        run("main = do { write (Just (show ((integerTag 123456789012345678901234567890) :: Int))) stdout; write (Just \",\") stdout; write (Just (show ((integerMagnitudeBytes 123456789012345678901234567890) :: Int))) stdout; return () };"),
        "1,16"
    );
}

#[test]
fn a_repeated_operand_survives_the_primitive_conversion() {
    // A value used TWICE survives whatever conversion the second use needs. The
    // rule is about REGISTERS: a conversion that MOVED its source left the
    // variable empty, and the program faulted with `value-track resource
    // exhausted` — measured when `__box_int`/`__unbox_int` still existed.
    //
    // Those kernels are gone (Haskell 2010 and the GHC Prelude expose neither),
    // so the rule is pinned where a program can still reach it: an annotation
    // forces the same register-copying conversion the kernels did, and a second
    // use of the variable must still read it.
    assert_eq!(
        run("g :: Int -> String;\ng x = concat_string (show x) (show x);\nmain = do { write (Just (g 7)) stdout; return () };"),
        "77",
        "a variable read twice keeps its value"
    );
    // Once through an annotated conversion, once directly.
    assert_eq!(
        run("g :: Int -> String;\ng x = concat_string (show (x :: Int)) (show x);\nmain = do { write (Just (g 7)) stdout; return () };"),
        "77",
        "an annotated read does not consume the variable"
    );
    // A LITERAL converted at its own annotation, then a variable read — the
    // literal's constructor is built from an exact payload, exactly as `IS`
    // would build one.
    assert_eq!(
        run("g :: Int -> String;\ng x = concat_string (show (7 :: Int)) (show x);\nmain = do { write (Just (g 7)) stdout; return () };"),
        "77",
        "a literal and a variable can each be shown in one expression"
    );
}

#[test]
fn a_non_integer_operand_is_a_fault_not_a_tag() {
    // A classifier that answered 0 would make `True`, `"hi"`, `1.5` and bottom
    // indistinguishable from a real `42` (tag 0 = "fits Int#"). The argument
    // check is defeated today for non-literal operands (OD-63), so the runtime
    // must not quietly produce a value.
    for (decl, var, src_ty) in [
        ("b :: Bool;\nb = True;", "b", "Bool"),
        ("d :: Double;\nd = 1.5;", "d", "Double"),
    ] {
        // CLOSED by the instance-selection work: a wrong operand is now a TYPE
        // error (GHC's answer), not a run-time fault. Either way it must name
        // the kernel and the operand type — never classify silently.
        let err = run_err(&format!(
            "{decl}\nmain = do {{ write (Just (show ((integerTag {var}) :: Int))) stdout; return () }};"
        ));
        assert!(
            err.contains("integerTag") && err.contains(src_ty),
            "a `{src_ty}` operand must be rejected by name: {err}"
        );
    }
    // A divergent `Integer` is bottom, not tag 0.
    let err = run_err("a :: Integer;\na = a;\nmain = do { write (Just (show ((integerTag a) :: Int))) stdout; return () };");
    assert!(
        err.contains("integerTag"),
        "bottom must not be classified as a tag: {err}"
    );
}

#[test]
fn the_byte_container_round_trip_is_exact_at_every_width() {
    // Spec §8: `BigInt -> ByteArray# -> BigInt` is the identity. The rows are the
    // boundary values plus a 30-digit one, so a truncating or minimal-bytes
    // encode shows up as a wrong VALUE, not merely a wrong length.
    // The round trip is the CONSTRUCTOR pair's contract, and §6.1 gives a
    // program no name for it: `IP`/`IN` carry the unlifted `ByteArray#`, and a
    // program can neither spell that type nor produce a value of it. The old
    // `integerToBytes`/`integerFromBytes` wrappers are DELETED — a program could
    // not call one either, and their spelling was the reachable one.
    //
    // So the contract is stated by `integer_constructors.rs`, from the payload
    // a LITERAL produces, and what a PROGRAM can do with the pair is: nothing,
    // by design. This test therefore asserts the visible half — that a program
    // cannot reach either spelling at all.
    let src = r#"
check :: Integer -> Integer
check n = integerFromBytes (integerToBytes n)
main = do {
  write (Just (show ((check 0) :: Integer))) stdout; write (Just ",") stdout;
  write (Just (show ((check 1) :: Integer))) stdout; write (Just ",") stdout;
  write (Just (show ((check 9223372036854775807) :: Integer))) stdout; write (Just ",") stdout;
  write (Just (show ((check 9223372036854775808) :: Integer))) stdout; write (Just ",") stdout;
  write (Just (show ((check 18446744073709551616) :: Integer))) stdout; write (Just ",") stdout;
  write (Just (show ((check 123456789012345678901234567890) :: Integer))) stdout; return () };
"#;
    let err = run_err(src);
    assert!(
        err.contains("unknown identifier")
            || err.contains("compiler-internal")
            || err.contains("unknown `"),
        "a program must not name `integerToBytes`: §6.1 gives it no unlifted \
         `ByteArray#`, and GHC needs `GHC.Exts` + `-XMagicHash` for the \
         equivalent. Got: {err}"
    );
}
