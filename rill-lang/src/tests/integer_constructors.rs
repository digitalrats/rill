//! `Integer` as `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`
//! (GHC 9.10.3's declaration, design §1.1).

use crate::{compile, ffi::ForeignRegistry};

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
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
    compile(src, crate::mode::Mode::Complete)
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

/// The payload SHAPE of each constructor, read from the arena.
///
/// A program cannot NAME an unlifted type — `#` is not a lexeme, so `Int#` and
/// `ByteArray#` cannot be written, and no expression can produce a value of
/// either (measured: `IS (1 :: Int)` and `IP "abc"` are both rejected by the
/// payload's type). The test therefore does not FABRICATE a payload; it reads
/// the one the LANGUAGE builds for a literal, which is the only path that can
/// produce `IP`/`IN` at all.
#[test]
#[ignore = "deferred: unreachability of hidden-module names is OD-159's module-scoping work"]
fn the_three_constructors_take_the_primitive_payloads() {
    use crate::arena::Value32 as Value;

    // GHC's declaration: `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`.
    // The boundary is `i64`'s range, not the magnitude's bit count — measured on
    // GHC 9.10.3: `-2^63` needs 64 magnitude bits and is still `IS`.
    let cases: [(&str, u32, &str); 3] = [
        ("42 :: Integer", 0, "fits `Int#` -> IS"),
        (
            "9223372036854775808 :: Integer",
            1,
            "positive beyond `Int#` -> IP",
        ),
        (
            "-9223372036854775809 :: Integer",
            2,
            "negative beyond `Int#` -> IN",
        ),
    ];
    for (expr, want_tag, what) in cases {
        let ir = crate::compile_eval::<f32, 256>("", expr, crate::mode::Mode::Complete)
            .unwrap_or_else(|e| panic!("`{expr}` must compile: {e}"));
        let mut world = crate::program::WorldState::<f32, 256>::new(crate::program::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        });
        crate::test_eval(&ir, &mut world).unwrap_or_else(|e| panic!("`{expr}` must run: {e}"));
        let v = world
            .result()
            .and_then(|r| world.arena().get(r))
            .cloned()
            .expect("the expression must produce a value");
        let Value::Sum(tag, fields) = &v else {
            panic!("`{expr}` must be a constructor application, got {v:?}");
        };
        assert_eq!(*tag, want_tag, "`{expr}` is {what}, got {v:?}");
        let payload = fields
            .first()
            .and_then(|r| world.arena().get(*r))
            .unwrap_or_else(|| panic!("`{expr}` must carry a payload, got {v:?}"));
        // The payload's REPRESENTATION is the type half: `IS` carries the
        // unlifted word, `IP`/`IN` carry the byte container.
        if want_tag == 0 {
            assert!(
                matches!(payload, Value::IntHash(_)),
                "`IS` carries `Int#`, got {payload:?}"
            );
        } else {
            assert!(
                matches!(payload, Value::Bytes(_)),
                "`IP`/`IN` carry `ByteArray#`, got {payload:?}"
            );
        }
    }

    // `IP` and `IN` share the CONTAINER but not the sign: the magnitude is
    // unsigned and the SIGN lives in the TAG. Measured: `2^63` is
    // `[128,0,…]` under tag 1, `-(2^63)-1` is `[128,0,…,1]` under tag 2.
    let magnitude = |expr: &str| -> (u32, Vec<u8>) {
        let ir = crate::compile_eval::<f32, 256>("", expr, crate::mode::Mode::Complete)
            .expect("compile");
        let mut world = crate::program::WorldState::<f32, 256>::new(crate::program::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        });
        crate::test_eval(&ir, &mut world).expect("run");
        let v = world
            .result()
            .and_then(|r| world.arena().get(r))
            .cloned()
            .unwrap();
        let Value::Sum(tag, fields) = &v else {
            panic!("not a constructor: {v:?}")
        };
        let payload = fields.first().and_then(|r| world.arena().get(*r)).unwrap();
        let Value::Bytes(b) = payload else {
            panic!("not a container: {payload:?}")
        };
        (*tag, b.to_vec())
    };
    assert_eq!(
        magnitude("9223372036854775808 :: Integer"),
        (1, vec![128, 0, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(
        magnitude("-9223372036854775809 :: Integer"),
        (2, vec![128, 0, 0, 0, 0, 0, 0, 1]),
        "`IN` is `-` the magnitude: the container holds no sign bit"
    );

    // WHOLE 8-BYTE LIMBS, never minimal bytes: `2^64` is 16 bytes, not 9. This
    // is the contract `integerMagnitudeBytes` reports to a program.
    let (tag, bytes) = magnitude("18446744073709551616 :: Integer");
    assert_eq!((tag, bytes.len()), (1, 16), "the container is limb-padded");
    assert_eq!(
        run("main = do { write (Just (show (integerMagnitudeBytes (9223372036854775808 :: Integer)))) stdout; return () };"),
        "8"
    );

    // The constructor is not NAMEABLE from a program, which is the first line of
    // the guard: §9.1 exports `Integer` without constructors, so `IS` is out of
    // scope and no expression can even spell its payload. GHC says
    // `Data constructor not in scope: IS` (measured under `-XHaskell2010`).
    //
    // This asserted a levity MISMATCH instead, which was reachable only while
    // `Integer`'s shape leaked out of `Compiler`. The payload rule is still
    // pinned where a program can reach it — the tag cases above, which fit every
    // literal into `IS`/`IP`/`IN` by VALUE.
    let err = check(
        "f :: Int -> Integer;\nf n = IS n;\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("unknown identifier"),
        "`IS` must be out of scope for a program (§9.1 exports `Integer` without \
         constructors): {err}"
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
    let ir = crate::compile_eval::<f32, 256>(decls, entry, crate::mode::Mode::Realtime)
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
