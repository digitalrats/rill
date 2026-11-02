//! Step 1 of the literal-constructor design: the primitive half.
//!
//! Nothing here changes existing behaviour; every test either exercises the new
//! primitives/transforms or pins a guarantee step 1 must not touch.

use rill_lang::{compile, ffi::ForeignRegistry};

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = compile::<f32, 256>(src, ForeignRegistry::new())
        .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// Compile `src` expecting a FAILURE, returning its detail.
fn check(src: &str) -> Result<(), String> {
    compile::<f32, 256>(src, ForeignRegistry::new())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn the_three_primitive_types_are_declared_and_nameable() {
    check("f :: Int# -> Int;\nf x = 1;\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("Int# is a registered type name");
    check(
        "f :: ByteArray# -> Int;\nf x = 1;\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .expect("ByteArray# is a registered type name");
    check("f :: Double# -> Int;\nf x = 1;\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("Double# is a registered type name");
}

#[test]
fn a_primitive_is_opaque_so_program_text_cannot_construct_one() {
    // `Int#` has no constructor and no literal, so a value of the type cannot be
    // written. The observable consequence: an `Int` is not an `Int#`, and there
    // is nothing else to put in its place. This is what will make a literal's
    // constructor unforgeable in step 2 (spec §1.4).
    let err = check("f :: Int# -> Int;\nf x = x;\nmain = do { write (Just (show_int (f 1))) stdout; return () };")
        .unwrap_err();
    // The reason must be the TYPE MISMATCH, not an unknown name: a test that
    // passed on `unknown type name` would pass whether or not the primitive is
    // declared, and would prove nothing about opacity.
    assert!(
        !err.contains("unknown type name"),
        "the primitive must be a known type, so the rejection is a mismatch: {err}"
    );
    assert!(
        err.contains("unify"),
        "an `Int` must not satisfy an `Int#` parameter: {err}"
    );
}

#[test]
fn the_constructor_choice_rule_is_pinned_on_both_sides_of_the_boundary() {
    // GHC 9.10.3 (design §1.2): 2^63-1 -> IS, 2^63 -> IP, -2^63 -> IS,
    // -2^63-1 -> IN. `-2^63` is the row that catches a bit-count rule: its
    // magnitude needs 64 bits, yet it fits `Int#` as two's complement.
    let src = r#"
main = do {
  write (Just (show_int (integerTag 9223372036854775807))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag 9223372036854775808))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag (-9223372036854775808)))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag (-9223372036854775809)))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag 0))) stdout; return () };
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
  write (Just (show_int (integerMagnitudeBytes 9223372036854775808))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerMagnitudeBytes 18446744073709551616))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerMagnitudeBytes 340282366920938463463374607431768211456))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerMagnitudeBytes 123456789012345678901234567890))) stdout; return () };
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
    let src = r#"
main = do {
  write (Just (show_int (boxInt (unboxInt 7)))) stdout; write (Just ",") stdout;
  write (Just (show_int (boxInt (unboxInt (-9223372036854775808))))) stdout; write (Just ",") stdout;
  write (Just (show_double (boxDouble (unboxDouble 1.5)))) stdout; return () };
"#;
    assert_eq!(run(src), "7,-9223372036854775808,1.5");
}

#[test]
fn a_primitive_is_one_word_so_only_the_named_transforms_reach_it() {
    // `Int#` holds one machine word, so `boxInt (unboxInt n)` prints `n` — the
    // value crosses the primitive boundary unchanged. Checked by PRINTING rather
    // than `==`, because `==` at `i64::MIN` is a separate pre-existing defect
    // (OD-62) that this step neither causes nor fixes.
    assert_eq!(
        run("main = do { write (Just (show_int (boxInt (unboxInt 7)))) stdout; return () };"),
        "7"
    );
    assert_eq!(
        run("main = do { write (Just (show_int (boxInt (unboxInt (-9223372036854775808))))) stdout; return () };"),
        "-9223372036854775808"
    );
    assert_eq!(
        run("main = do { write (Just (show_double (boxDouble (unboxDouble 1.5)))) stdout; return () };"),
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
        run("main = do { write (Just (show_integer (fromInteger (5 :: Integer)))) stdout; return () };"),
        "5"
    );
    // The sum needs ONE annotation reaching both operands: without it the second
    // `fromInteger` has no concrete expectation, which is the same defect in its
    // other spelling (measured: `expected type unknown`). GHC answers 11 either
    // way.
    assert_eq!(
        run("main = do { write (Just (show_integer ((fromInteger 5 :: Integer) + (fromInteger 6 :: Integer)))) stdout; return () };"),
        "11"
    );
    // ... and it ABORTS at an unknown expectation, where GHC answers 1. Step 2
    // replaces the method-site abort with a residual (spec §1.6); this assertion
    // then flips to a successful run.
    let err = check(
        "main = do { write (Just (show_integer (numerator ((1 :: Integer) % fromInteger (2 :: Integer))))) stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("expected type is not concrete"),
        "the pinned defect must be the method-site abort, got: {err}"
    );
}

#[test]
fn step_one_added_primitives_and_changed_no_existing_behaviour() {
    // The exactness guarantees the spec forbids step 1 from touching (§8).
    assert_eq!(
        run("r :: Ratio Integer;\nr = 0.1;\nmain = do { write (Just (show_integer (numerator r))) stdout; write (Just \"/\") stdout; write (Just (show_integer (denominator r))) stdout; return () };"),
        "1/10"
    );
    // A 30-digit Integer literal is still exact through the OLD path.
    assert_eq!(
        run("main = do { write (Just (show_integer 123456789012345678901234567890)) stdout; return () };"),
        "123456789012345678901234567890"
    );
    // And the new primitives agree with it about the same value's shape: it does
    // not fit Int#, and its magnitude needs 2 limbs.
    assert_eq!(
        run("main = do { write (Just (show_int (integerTag 123456789012345678901234567890))) stdout; write (Just \",\") stdout; write (Just (show_int (integerMagnitudeBytes 123456789012345678901234567890))) stdout; return () };"),
        "1,16"
    );
}
