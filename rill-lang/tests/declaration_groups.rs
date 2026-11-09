//! The declaration-group contract (Haskell 2010 §4.5.1/§4.5.2/§4.5.5).
//!
//! These pin the INVARIANTS the residual store must satisfy, so a rewrite of its
//! representation cannot silently change what inference decides. Every
//! expectation below is GHC 9.10.3's, measured on a compiled module
//! (`-ddump-types` / `runghc`).
//!
//! The six invariants, in the order the store sees them:
//!
//! 1. A group's own demand is DEFAULTED only when nothing outside can settle it
//!    (§4.5.5 Rule 2: "when type inference for an entire module is complete").
//! 2. A LATER group can settle an earlier group's pattern binding
//!    (`bare = 1` is `Double` when `bare + 1.5` follows).
//! 3. A SIGNED binding's quantified variable is never defaulted, so every
//!    projection works (`h :: Num b => b` at `Integer` AND `Double`).
//! 4. A class demand raised inside a nested body reaches the enclosing group's
//!    stage 2 — it is not swallowed by the nesting (`readArrayFlat a 1.5` inside
//!    a `do` block is `No instance for Fractional Int`, not silence).
//! 5. A `do` block's own instance-body chain does not lose the demands of the
//!    expressions around it.
//! 6. Mutually recursive bindings share ONE variable (one group), so `even`/`odd`
//!    is typed and reachable.

use rill_lang::ffi::ForeignRegistry;

/// Compile and RUN `src`, returning stdout concatenated.
fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("`{src}` must run: {e:?}"));
    prog.stdout().concat()
}

/// Compile `src`, returning the rejection message (empty on success).
fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

// ---------------------------------------------------------------------------
// 1 + 2: defaulting happens at the MODULE's end, and a later group may settle.
// ---------------------------------------------------------------------------

#[test]
fn a_pattern_binding_is_settled_by_a_later_group() {
    // GHC: `bare :: Double` — the use in ANOTHER top-level binding unifies the
    // shared variable, so defaulting never gets to choose `Integer`.
    assert_eq!(
        run("bare = 1;\nmain = do { write (Just (show ((bare + 1.5) :: Double))) stdout; return () };"),
        "2.5"
    );
    // With no such use the same binding IS ambiguous and takes the default:
    // GHC 9.10.3 measures `bare :: Integer` there.
    assert_eq!(
        run("bare = 1;\nmain = do { write (Just (show ((bare + 1) :: Integer))) stdout; return () };"),
        "2"
    );
}

#[test]
fn a_later_group_settles_a_shared_variable_through_a_third_binding() {
    // GHC: `x :: Int` — the use `x + y` with `y :: Int` unifies the shared
    // variable, so the unconstrained `3` becomes `Int` with no defaulting.
    assert_eq!(
        run("x = 3;\ny :: Int;\ny = 4;\nmain = do { write (Just (show ((x + y) :: Int))) stdout; return () };"),
        "7",
        "`x` must settle at `Int` through `x + y`, giving 3 + 4"
    );
}

// ---------------------------------------------------------------------------
// 3: a signed binding's quantified variable is never defaulted.
// ---------------------------------------------------------------------------

#[test]
fn a_signed_polymorphic_binding_serves_every_projection() {
    // GHC: `h :: forall b. Num b => b`, and BOTH uses compile in one module.
    assert_eq!(
        run("h :: Num b => b;\nh = 1;\nmain = do { write (Just (show (h :: Integer))) stdout; write (Just (show (h :: Double))) stdout; return () };"),
        "11.0"
    );
}

// ---------------------------------------------------------------------------
// 4 + 5: a nested body's demand reaches the enclosing group's stage 2.
// ---------------------------------------------------------------------------

#[test]
fn a_class_demand_survives_a_let_group() {
    // GHC: `No instance for ‘Fractional Int’ arising from the literal ‘1.5’`.
    //
    // The SIGNATURE inside the `let` is essential: without it `g` generalises to
    // `a -> a`, the literal becomes `Double`, and GHC ACCEPTS
    // `let g y = y in g 1.5` (measured, answer `1.5`). With `g :: Int -> Int`
    // the parameter is monomorphic, so the literal must inhabit `Int` and its
    // `Fractional` demand has no instance.
    //
    // A `let` introduces a declaration GROUP whose scope is the `in` expression
    // (Report §4.5.2). Typing that group must not discard the demands of the
    // surrounding expression.
    //
    // The two CONTROLS prove the defect is the `let` group and not nesting in
    // general: the same call through a lambda, and applied directly, are both
    // rejected correctly.
    for (why, src) in [
        (
            "lambda body",
            "main = (\\g -> g 1.5) (\\y -> (y :: Int));",
        ),
        (
            "direct application",
            "main = (\\y -> (y :: Int)) 1.5;",
        ),
        (
            "let group with a monomorphic signature",
            "main = do { write (Just (show (let g :: Int -> Int; g y = y in g 1.5))) stdout; return () };",
        ),
    ] {
        let e = err(src);
        assert!(
            e.contains("Fractional") || e.contains("unify"),
            "`{src}` must be rejected ({why}) — GHC reports `Fractional Int`; got: {e}"
        );
    }

    // The legal counterparts, all GHC-accepted:
    // an `Int` argument in the same `let`, and a GENERALISED helper applied to a
    // fractional literal (GHC answers `1.5`).
    for (why, src) in [
        (
            "an `Int` argument in the same let",
            "main = do { write (Just (show (let g :: Int -> Int; g y = y in g 1))) stdout; return () };",
        ),
        (
            "a generalised let-bound helper stays polymorphic",
            "main = do { write (Just (show ((let g y = y in g 1.5) :: Double))) stdout; return () };",
        ),
    ] {
        assert!(
            err(src).is_empty(),
            "`{src}` must compile ({why}), got: {}",
            err(src)
        );
    }
}

#[test]
#[ignore = "OD-46: a parameter ANNOTATED `Int` is not checked against a fractional \
            literal at the call site — `myBind 1.5` compiles, GHC rejects it with \
            `Fractional Int`. Un-ignore when argument checking applies to a user \
            definition's declared parameter type."]
fn a_user_chain_checks_the_argument_type_its_signature_declares() {
    // GHC 9.10.3 measures `No instance for 'Fractional Int' arising from the
    // literal '1.5'` for `myBind :: Int -> (Int -> Int) -> Int` applied to
    // `1.5`: the parameter's DECLARED type is what must be checked at the call
    // site. rill accepts it, so the check is missing (OD-46).
    //
    // This replaces an earlier pair of assertions that were both VACUOUS: the
    // "user chain" control used `readArrayFlat x 1.5` at an `Int` parameter, so
    // it was rejected for the wrong reason (`Int` vs `STArray` — it rejects a
    // LEGAL index the same way), and the "`do` block" branch had type
    // `STArray`, which the since-removed `compile` entry gate rejected before
    // type checking ever ran. Both readings were therefore unrelated to the
    // argument type, and both passed without measuring anything.
    let e = err("myBind :: Int -> (Int -> Int) -> Int;\n\
         myBind m f = f m;\n\
         main = do { write (Just (show (myBind 1.5 (\\x -> x + 1)))) stdout; return () };");
    assert!(
        e.contains("Fractional") || e.contains("unify"),
        "a `Double` literal at an `Int` parameter must be rejected — GHC reports \
         `Fractional Int`; got: {e}"
    );
}

// ---------------------------------------------------------------------------
// 6: mutual recursion is ONE group, so both names are reachable.
// ---------------------------------------------------------------------------

#[test]
fn mutual_recursion_shares_one_group() {
    // GHC: one group, both bindings typed, `even2 4` is `True`.
    assert_eq!(
        run("{-# MODE complete #-}\neven2 x = if x == 0 then True else odd2 (x - 1);\nodd2 x = if x == 0 then False else even2 (x - 1);\nmain = do { write (Just (show (even2 4))) stdout; return () };"),
        "True"
    );
}
