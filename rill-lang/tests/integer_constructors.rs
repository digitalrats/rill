//! `Integer` as `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`
//! (GHC 9.10.3's declaration, design §1.1).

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

/// Compile `src` expecting a FAILURE, returning its detail.
fn check(src: &str) -> Result<(), String> {
    compile(src, rill_lang::mode::Mode::Complete)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn integer_is_a_type_whose_constructors_are_matchable() {
    // The three constructors exist, their payload types are `Int#`/`ByteArray#`,
    // and a `case` over them TYPECHECKS. This task is the TYPE half: the runtime
    // still holds a leaf, so the match below cannot succeed yet and the
    // constructor-choice test belongs to the task that changes the
    // representation (the next one). Asserting the TYPE keeps this task's
    // promise honest instead of borrowing the next task's behaviour.
    check(
        "f :: Integer -> Int;\nf x = case x of { IS _ -> 0; IP _ -> 1; IN _ -> 2 };\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .expect("IS/IP/IN are matchable constructors of Integer");
}

#[test]
fn the_three_constructors_take_the_primitive_payloads() {
    // The signature is GHC's: `IS` carries `Int#`, `IP`/`IN` carry `ByteArray#`.
    // Those payload TYPES are not nameable in source (measured: `#` is a symbol
    // character, so `Int#` reads as `Int #`), so a payload is reachable only
    // through a kernel that PRODUCES it.
    //
    // `IS` has such a kernel no longer: `__unbox_int`/`__box_int` were removed
    // because Haskell 2010 and GHC expose no such pair (§9 has zero occurrences
    // — `I#` and a pattern are what GHC uses). The positive half of this test
    // therefore pins the payloads that still HAVE a producing kernel, and the
    // rejection below pins `IS`'s typing.
    check("f :: Integer -> Integer;\nf b = IP (__integer_to_bytes b);\ng :: Integer -> Integer;\ng b = IN (__integer_to_bytes b);\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("IP and IN take a byte-array payload");
    // And a wrong payload is rejected, which is what makes the constructor a
    // typed value rather than an untyped tag.
    let err = check(
        "f :: Int -> Integer;\nf n = IS n;\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("unify") || err.contains("unlifted"),
        "a boxed Int must not satisfy `IS`'s payload: {err}"
    );
}

#[test]
fn the_type_keeps_its_registry_key_so_instances_still_apply() {
    // `value_type_key(Con("Integer", []))` must still be `"Integer"`: otherwise
    // every `instance … Integer` in the prelude silently stops matching.
    assert_eq!(
        run("main = do { write (Just (show ((1 :: Integer) + (2 :: Integer)))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("r :: Ratio Integer;\nr = (1 :: Integer) % 2;\nmain = do { write (Just (show ((numerator r) :: Integer))) stdout; return () };"),
        "1"
    );
}

#[test]
fn the_constructor_is_chosen_by_value_at_runtime() {
    // Same boundary as step 1's `integerTag`, now observable through the VALUE:
    // 2^63-1 fits a machine word (IS), 2^63 does not (IP), -2^63 does (IS).
    let tag = "f :: Integer -> Int;\nf x = case x of { IS _ -> 0; IP _ -> 1; IN _ -> 2 };\nmain = do { write (Just (show ((f 9223372036854775807) :: Int))) stdout; write (Just \",\") stdout; write (Just (show ((f 9223372036854775808) :: Int))) stdout; write (Just \",\") stdout; write (Just (show ((f (-9223372036854775808)) :: Int))) stdout; write (Just \",\") stdout; write (Just (show ((f (-9223372036854775809)) :: Int))) stdout; return () };";
    assert_eq!(run(tag), "0,1,0,2");
}

#[test]
fn integers_order_by_value_not_by_constructor_tag() {
    // The structural sum arm orders by constructor TAG: IS=0, IP=1, IN=2. That
    // says `IN` > `IP`, i.e. `-2^63-1 > 2^63`, which is backwards. GHC answers
    // these by its hand-written `instance Ord Integer`.
    assert_eq!(
        run("main = do { write (Just (show ((-9223372036854775809) < (9223372036854775808 :: Integer)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("main = do { write (Just (show ((9223372036854775808 :: Integer) > (1 :: Integer)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("main = do { write (Just (show ((-9223372036854775809) == (-9223372036854775809)))) stdout; return () };"),
        "True"
    );
    // The OD-62 lesson, at this type: a negated literal compared to a bound one.
    assert_eq!(
        run("a :: Integer;\na = 0 - 100;\nmain = do { write (Just (show (a == (-100)))) stdout; return () };"),
        "True"
    );
}

#[test]
fn a_thirty_digit_value_survives_the_round_trip_through_its_representation() {
    // A decode that truncated to `i64` (or an encode that kept only the low
    // word) shows up as a wrong VALUE here, not as a wrong tag.
    assert_eq!(
        run("main = do { write (Just (show (123456789012345678901234567890 + (0 :: Integer)))) stdout; return () };"),
        "123456789012345678901234567890"
    );
    assert_eq!(
        run("main = do { write (Just (show (gcd (123456789012345678901234567890 :: Integer) (98765432109876543210987654321 :: Integer)))) stdout; return () };"),
        "900000000090000000009"
    );
}

/// The IR of `decls` + `entry`, as text (the shape is what these tests assert).
fn ir_text(decls: &str, entry: &str) -> String {
    let ir = rill_lang::compile_eval::<f32, 256>(decls, entry, rill_lang::mode::Mode::Strict)
        .expect("the program must compile");
    format!("{ir:?}")
}

#[test]
fn an_integer_literal_reaches_the_ir_as_a_constructor_application() {
    // `42` is `fromInteger (IS 42#)`: the ARGUMENT is a constructor application,
    // so the IR must contain the sum and must NOT contain the old
    // exact-`BigInt` literal instruction.
    let small = ir_text("", "show (42 :: Integer)");
    assert!(
        small.contains("ValueConstructSum"),
        "`42` must be a constructor application"
    );
    assert!(
        !small.contains("ValueConstInteger"),
        "the literal instruction must be gone"
    );
    // A value that does not fit `IS` uses `IP`'s byte payload instead.
    let big = ir_text("", "show (9223372036854775808 :: Integer)");
    assert!(big.contains("ValueConstructSum"), "`2^63` must be `IP`");
    assert!(
        big.contains("ValueConstBytes"),
        "`IP` carries byte magnitude"
    );
    assert!(!big.contains("ValueConstInteger"));
    // And the negative side uses `IN`.
    let neg = ir_text("", "show ((-9223372036854775809) :: Integer)");
    assert!(neg.contains("ValueConstructSum") && neg.contains("ValueConstBytes"));
    assert!(!neg.contains("ValueConstInteger"));
}

#[test]
fn the_ratio_fields_are_constructor_applications_too() {
    // `0.1 :: Ratio Integer` builds `num`/`den` as `Integer` values, so its
    // fields are constructors and no literal instruction survives.
    let text = ir_text("r :: Ratio Integer;\nr = 0.1;", "numerator r");
    assert!(text.contains("ValueConstructSum"));
    assert!(!text.contains("ValueConstInteger"));
}

#[test]
fn from_integer_is_the_identity_at_integer() {
    // §6.4.1: the argument is already an `Integer`, so the instance cannot
    // convert it — `fromInteger (n :: Integer)` must BE `n`, at every width.
    assert_eq!(
        run("main = do { write (Just (show ((fromInteger (123456789012345678901234567890 :: Integer)) :: Integer))) stdout; return () };"),
        "123456789012345678901234567890"
    );
    assert_eq!(
        run("main = do { write (Just (show ((fromInteger (-9223372036854775809 :: Integer)) :: Integer))) stdout; return () };"),
        "-9223372036854775809"
    );
}

#[test]
fn the_transformer_reaches_every_num_instance_through_its_own_body() {
    let g = "g :: Num a => a;\ng = fromInteger (5 :: Integer);\n";
    assert_eq!(
        run(&format!(
            "{g}main = do {{ write (Just (show (g :: Int))) stdout; return () }};"
        )),
        "5"
    );
    assert_eq!(
        run(&format!(
            "{g}main = do {{ write (Just (show (g :: Double))) stdout; return () }};"
        )),
        "5.0"
    );
    // `Ratio Integer`'s `Num` instance must supply `fromInteger` from its OWN
    // equation. Measured on the step-2 tree this is REJECTED with
    // `no instance of Num for Ratio Integer (constraint of g)`.
    assert_eq!(
        run(&format!("{g}main = do {{ write (Just (show ((numerator (g :: Ratio Integer)) :: Integer))) stdout; return () }};")),
        "5"
    );
}

#[test]
fn a_transformer_argument_of_the_wrong_type_is_a_type_error() {
    // Measured: this COMPILES today and faults at run time with
    // "`fromInteger` needs an integer operand". GHC rejects it.
    let err = check(
        "main = do { write (Just (show ((fromInteger 1.5) :: Integer))) stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("Integer") || err.contains("Fractional") || err.contains("unify"),
        "a `Double` argument must be rejected at compile time: {err}"
    );
}

#[test]
fn no_literal_instruction_survives_in_the_ir() {
    // The architectural goal: a literal is a constructor application or a
    // primitive constant, never its own instruction. These four programs cover
    // both numeric kinds at both target shapes.
    let cases = [
        ("a small integer", "", "show (42 :: Integer)"),
        (
            "a large integer",
            "",
            "show (9223372036854775808 :: Integer)",
        ),
        (
            "a negative integer",
            "",
            "show ((-9223372036854775809) :: Integer)",
        ),
        ("a double", "", "show (3.14 :: Double)"),
        ("a ratio", "r :: Ratio Integer;\nr = 0.1;", "numerator r"),
    ];
    for (what, decls, entry) in cases {
        let text = ir_text(decls, entry);
        // `ValueConstRational` no longer EXISTS (removed as dead), so asserting
        // its absence would pass vacuously; `ValueConstInteger` is gone too.
        //
        // A `Double`-targeted fractional literal MUST become the fused
        // `ValueConstDouble`: GHC 9.10.3 measures `print (3.14 :: Double)` as
        // `D# 3.14##` — one unlifted constant, no `Ratio` and no
        // `fromRational`. This test used to assert the opposite (that a
        // fractional literal must reach `fromRational`), which pinned the
        // three-way confusion between a literal, its converter and a lifted
        // constructor as if it were the contract.
        if what == "a double" {
            assert!(
                text.contains("ValueConstDouble"),
                "`{what}` must be the fused `ValueConstDouble` (GHC: `D# 3.14##`), got: {text}"
            );
        } else {
            assert!(
                !text.contains("ValueConstDouble"),
                "`{what}` must not produce `ValueConstDouble`"
            );
        }
    }
}
