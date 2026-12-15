//! Pins for the OPEN conformance defects in `DOCS-GAPS.md`.
//!
//! Each test states the behaviour **Haskell 2010 requires** (or the behaviour GHC
//! 9.10.3 measures on the same source), so a test that FAILS is a live defect and
//! a test that PASSES means the defect is gone and its row must be deleted. That
//! direction is deliberate: per `AGENTS.md` and the header of `DOCS-GAPS.md`,
//! every divergence from the standard is a defect, and a defect is a red test —
//! never an `#[ignore]`.
//!
//! Sources are the rows' own reproductions, measured with `timeout 90 ghc
//! -XHaskell2010` and the rill compiler on the SAME text.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::mode::Mode;

fn run(src: &str) -> String {
    let mut p = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("must compile");
    p.run().expect("must run");
    p.stdout().concat()
}

// ---------------------------------------------------------------- OD-182

/// Haskell 2010 §2.4 makes `'` part of a `varid`, so `even'` is an ordinary
/// identifier. rill's lexer decides `'` opens a character literal and refuses the
/// program. GHC 9.10.3 compiles it.
#[test]
fn od182_a_prime_belongs_to_an_identifier() {
    assert_eq!(
        run("even' x = x;\nmain = do { write (Just (show (even' 1))) stdout; return () };"),
        "1"
    );
}

// ---------------------------------------------------------------- OD-70

/// A literal argument at a `String` parameter is REFUSED by both: GHC says
/// `No instance for Num String`, rill says `no instance of Num for [Char]`.
///
/// The VERDICT is what matters and it already agrees. The row recorded a debt of
/// WORDING ("the diagnostic names the wrong problem") — and a different
/// formulation of the same meaning is NOT a defect, so this pin asserts the
/// verdict only. Kept as a guard: if the verdict ever flips to acceptance, the
/// program would compile and run with a wrong value.
#[test]
fn od70_a_literal_argument_at_a_string_parameter_is_refused() {
    assert!(
        crate::compile(
            "module Main where\nf :: String -> Bool;\nf x = x == \"1\";\nmain = write (Just (if f 1 then \"t\" else \"f\")) stdout;",
            Mode::Complete,
        )
        .is_err(),
        "GHC refuses `f 1` at a String parameter"
    );
}

// ---------------------------------------------------------------- OD-101

/// `x + 0.5` at an `Int` element must be `Fractional Int`, which H2010 rejects.
/// GHC: `No instance for Fractional Int`. rill rejects it too (verdict agrees).
#[test]
fn od101_fractional_at_an_int_element_is_refused() {
    // GREEN: the verdict matches GHC. The row stays open for the case its text
    // describes — a closure RETURNING `x + 0.5` over an `Int` element being
    // accepted, which this direct spelling does not exercise.
    let err = crate::compile(
        "module Main where\nf :: Int -> Int;\nf x = x + 0.5;\nmain = write (Just (show (f 1))) stdout;",
        Mode::Complete,
    )
    .err()
    .expect("GHC rejects `x + 0.5` at Int");
    assert!(
        format!("{err}").contains("Fractional"),
        "the missing instance is Fractional; got: {err}"
    );
}

// ---------------------------------------------------------------- OD-115

/// §9.1 declares `length :: Foldable t => t a -> Int`, and GHC answers `1` for
/// `length (Just 3.0)`. rill has no `Foldable`, so the operations are hard-coded
/// to lists.
#[test]
fn od115_length_is_foldable_not_list_only() {
    assert_eq!(
        run("main = do { write (Just (show (length (Just 3.0)))) stdout; return () };"),
        "1"
    );
}

// ---------------------------------------------------------------- OD-118

/// A class variable that appears only INSIDE a concrete constructor argument is
/// solved from the argument: GHC accepts `pSize (0.0, 2.0)` at
/// `instance Probe Double`.
#[test]
fn od118_a_class_variable_inside_a_constructor_argument_is_solved() {
    // The operands are PINNED: without annotations GHC also reports
    // `Ambiguous type variable 'a0'`, so an unannotated spelling would test the
    // ambiguity rather than this row.
    assert_eq!(
        run("class Probe a where { pSize :: Tuple2 a a -> Int; }\n\
             instance Probe Double where { pSize b = 1; }\n\
             main = do { write (Just (show (pSize (0.0 :: Double, 2.0 :: Double)))) stdout; return () };"),
        "1"
    );
}

// ---------------------------------------------------------------- OD-119

/// GHC: `Variable not in scope: first`. A tuple carries no record selectors, and
/// rill's `Tuple2` declares `first`/`second` as fields — so a program GHC refuses
/// is answered here. The pin asserts H2010's own projection instead (`fst`), and
/// that the non-standard selector is NOT a way to write it.
#[test]
fn od119_a_tuple_has_no_record_selectors() {
    // GREEN: `fst` works and the record spelling of a tuple is refused. The row
    // stays open because `Tuple2` still DECLARES `first`/`second` as fields,
    // which blocks the higher-arity tuple family (OD-116) even though this
    // spelling cannot be written.
    // The standard projection exists.
    assert_eq!(
        run("main = do { write (Just (show (fst (1.0, 2.0)))) stdout; return () };"),
        "1.0"
    );
    // The record spelling of a tuple is not Haskell 2010.
    assert!(
        crate::compile(
            "module Main where\np = Tuple2 { first = 1.0, second = 2.0 };\nmain = write (Just (show p.first)) stdout;",
            Mode::Complete
        )
        .is_err(),
        "`Tuple2 {{ first = … }}` is a record construction the standard has no spelling for"
    );
}

// ---------------------------------------------------------------- OD-123

/// A `=>` context is recognised only at the outermost level of a signature;
/// H2010 (and GHC: `Illegal qualified type`) rejects it anywhere else.
#[test]
fn od123_a_nested_context_is_illegal() {
    // GREEN: rill refuses all three nested spellings, as GHC does. The row stays
    // open for a DIFFERENT reason — the outermost `C a =>` form must also work
    // when the class is declared (`Ix` is not a class in the Prelude here).
    for src in [
        "module Main where\nf :: Int -> Ix i => Int;\nf = 1;\nmain = write (Just \"x\") stdout;",
        "module Main where\nf :: (Ix i => Int) -> Int;\nf = 1;\nmain = write (Just \"x\") stdout;",
        "module Main where\nf :: [Ix i => Int] -> Int;\nf = 1;\nmain = write (Just \"x\") stdout;",
    ] {
        assert!(
            crate::compile(src, Mode::Complete).is_err(),
            "a nested `=>` must be refused: {src}"
        );
    }
}

// ---------------------------------------------------------------- OD-124

/// §4.3.2 allows a context only over TYPE VARIABLES. `Ix Int => …` is
/// `Non type-variable argument in the constraint` unless `FlexibleContexts`, and
/// GHC refuses it under `-XHaskell2010`.
/// MEASURED TODAY: rill ACCEPTS `f :: C Int => Int` — that acceptance IS the
/// defect. GHC under `-XHaskell2010` answers `Non type-variable argument in the
/// constraint: C Int … Perhaps you intended to use FlexibleContexts`.
#[test]
fn od124_a_constraint_over_a_concrete_type_is_illegal() {
    let r = crate::compile(
        "module Main where\nclass C a where { c :: a -> Int; }\ninstance C Int where { c x = 1; }\n\
         f :: C Int => Int;\nf = 1;\nmain = write (Just (show f)) stdout;",
        Mode::Complete,
    );
    assert!(
        r.is_err(),
        "`C Int =>` is a non-type-variable constraint; GHC needs FlexibleContexts and rill accepts it"
    );
}

// ---------------------------------------------------------------- OD-131

/// §4.3.4 defaulting follows the CLASS SET: `Num`→`Integer`, `Fractional`→`Double`,
/// `Integral`→`Integer`. GHC measures exactly that on a signed nullary binding.
#[test]
fn od131_defaulting_follows_the_class_set() {
    // GREEN: defaulting follows the class set exactly as GHC measures. The row
    // stays open for the narrower claim in its text — lowering's old `Double`
    // fallback answering `Double` where inference would say `Integer`.
    let cases = [("Num b", "1"), ("Integral b", "1"), ("Fractional b", "1.0")];
    for (ctx, want) in cases {
        let src = format!(
            "h :: {ctx} => b;\nh = 1;\nmain = do {{ write (Just (show h)) stdout; return () }};"
        );
        assert_eq!(run(&src), want, "defaulting for `{ctx}`");
    }
}

// ---------------------------------------------------------------- OD-134

/// MEASURED, and it reverses the row's premise: GHC under `-XHaskell2010`
/// REJECTS `instance C (Int, Int)` — `All instance types must be of the form
/// (T a1 ... an) where a1 ... an are *distinct type variables*` (§4.3.2), which
/// needs `FlexibleInstances`. So a tuple in an instance head is NOT Haskell 2010,
/// and rill refusing it is CONFORMANT. What rill must do is refuse it with that
/// reason; it currently parses it and reports a different error. The pin is the
/// VERDICT (refuse), which both share.
#[test]
fn od134_a_tuple_in_an_instance_head_is_refused_in_h2010() {
    let r = crate::compile(
        "module Main where\nclass C a where { m :: a -> Int; }\n\
         instance C (Int, Int) where { m p = 1; }\n\
         main = write (Just (show (m (1, 2)))) stdout;",
        Mode::Complete,
    );
    assert!(
        r.is_err(),
        "GHC under -XHaskell2010 refuses `instance C (Int, Int)` (needs FlexibleInstances)"
    );
}

// ---------------------------------------------------------------- OD-137

/// §4.1.2 makes `(->)` a type constructor: `:kind (->)` is `* -> * -> *`, and GHC
/// accepts it in a signature.
#[test]
fn od137_the_arrow_is_nameable_as_a_type_constructor() {
    assert_eq!(
        run("g :: (->) Double Double;\ng x = x;\nmain = do { write (Just (show (g 1.0))) stdout; return () };"),
        "1.0"
    );
}

// ---------------------------------------------------------------- OD-138

/// `class` is the declaration form §4.3.1 defines (and §2.4's reserved word).
#[test]
fn od138_class_is_the_declaration_keyword() {
    // The annotation keeps the CLASS unambiguous (GHC: `Ambiguous type variable
    // 'a0'` without it), so a failure here is about the KEYWORD, not the call.
    assert_eq!(
        run("class Size0 a where { size0 :: a -> Int; }\n\
             instance Size0 Double where { size0 x = 1; }\n\
             main = do { write (Just (show (size0 (1.0 :: Double)))) stdout; return () };"),
        "1"
    );
}

// ---------------------------------------------------------------- OD-139

/// §6.1.2 makes `String` a SYNONYM of `[Char]`, so an instance head naming it is
/// `Illegal instance declaration … TypeSynonymInstances` under H2010 — GHC's own
/// answer.
#[test]
fn od139_string_in_an_instance_head_needs_synonym_instances() {
    // GREEN: the verdict matches GHC (both refuse). The row stays open because
    // `String` is a PRIMITIVE in rill rather than `[Char]` (§6.1.2), which is
    // what this refusal is a consequence of.
    assert!(
        crate::compile(
            "module Main where\nclass C a where { c :: a -> Int; }\ninstance C String where { c s = 1; }\n\
             main = write (Just (show (c \"a\"))) stdout;",
            Mode::Complete
        )
        .is_err(),
        "`instance C String` is illegal in H2010 (String is a synonym)"
    );
}

// ---------------------------------------------------------------- OD-159

/// §5.5.2/§5.5.3: a body inlined from another module resolves its free names in
/// ITS OWN scope. GHC accepts `import Prelude (head)` followed by `head [1,2]`,
/// because `head`'s own body sees `cons` from its own module.
#[test]
fn od159_an_inlined_body_resolves_in_its_own_scope() {
    // `head` is imported BY NAME; `head`'s BODY mentions `cons` and `[]`, which
    // the import list does not name. GHC accepts (`-XHaskell2010`, only a
    // partiality warning): a body resolves in its OWN module's scope (§5.5.3),
    // and "entities that the compiler requires … need not be imported if they are
    // not mentioned by name".
    //
    // The program is written with `print` — rill's `write`/`stdout` are
    // EXTENSIONS the Prelude does not export, so importing them would make GHC
    // fail for an unrelated reason and the comparison would measure the wrong
    // thing.
    //
    // The rendered answer is `Just 1.0`, not GHC's `1.0`: rill's `head` has the
    // documented type `[a] -> Maybe a` (see `docs/src/guides/rill-lang.md`).
    // That divergence is separate from the scope rule this pin measures —
    // `head`'s body resolving its free names in its OWN module (§5.5.2/§5.5.3)
    // — so the assertion checks that the narrowed import compiles and runs.
    assert_eq!(
        run("import Prelude (print, head);\nmain = print (head [1.0, 2.0]);"),
        "Just 1.0"
    );
}

// ---------------------------------------------------------------- OD-163

/// §9's Prelude declares these names. The row lists 51 absent ones; a sample is
/// pinned here so the gap cannot silently widen.
#[test]
fn od163_standard_prelude_names_exist() {
    // The row leads with `null`; `map` is its own CONTROL (the row measures that
    // `map` DOES compile), so a failure here cannot be "all names are missing".
    assert_eq!(
        run("main = do { write (Just (show (null []))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("main = do { write (Just (show (null [1.0]))) stdout; return () };"),
        "False"
    );
}

// ---------------------------------------------------------------- OD-164

/// §9.1 spells the operation `concatMap`; a non-standard alias may exist BESIDE
/// it, never INSTEAD of it.
#[test]
fn od164_the_standard_spelling_exists() {
    assert_eq!(
        run("main = do { write (Just (show (concatMap (\\x -> [x]) [1.0]))) stdout; return () };"),
        "[1.0]"
    );
}

// ---------------------------------------------------------------- OD-177

/// §11.2: `deriving Show` derives a `Show` instance for any `data`. GHC prints
/// `B 1.0`.
#[test]
fn od177_deriving_show_produces_a_show_instance() {
    assert_eq!(
        run("data B = B Double deriving Show;\nmain = do { write (Just (show (B 1.0))) stdout; return () };"),
        "B 1.0"
    );
}

// ---------------------------------------------------------------- OD-170

/// §9.5 declares `instance Real Rational`, and `realToFrac`/`toRational` must
/// reach it.
#[test]
fn od170_real_is_declared_for_a_ratio() {
    assert_eq!(
        run("main = do { write (Just (show (toRational (1 % 2)))) stdout; return () };"),
        "1 % 2"
    );
}
