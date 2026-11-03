//! `Integer` as `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`
//! (GHC 9.10.3's declaration, design §1.1).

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
    check(
        "f :: Int# -> Integer;\nf w = IS w;\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .expect("IS takes an Int#");
    check("f :: ByteArray# -> Integer;\nf b = IP b;\ng :: ByteArray# -> Integer;\ng b = IN b;\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("IP and IN take a ByteArray#");
    // And a wrong payload is rejected, which is what makes the constructor a
    // typed value rather than an untyped tag.
    let err = check(
        "f :: Int -> Integer;\nf n = IS n;\nmain = do { write (Just \"ok\") stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("unify") || err.contains("Int#"),
        "a boxed Int must not satisfy `IS`'s Int# payload: {err}"
    );
}

#[test]
fn the_type_keeps_its_registry_key_so_instances_still_apply() {
    // `value_type_key(Con("Integer", []))` must still be `"Integer"`: otherwise
    // every `instance … Integer` in the prelude silently stops matching.
    assert_eq!(
        run("main = do { write (Just (show_integer ((1 :: Integer) + (2 :: Integer)))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("r :: Ratio Integer;\nr = (1 :: Integer) % 2;\nmain = do { write (Just (show_integer (numerator r))) stdout; return () };"),
        "1"
    );
}
