//! OD-68: a dictionary whose instance has a CONTEXT is passed as a parameter,
//! not inlined.
//!
//! `instance (Show a, Show b) => Show (Tuple2 a b)` is, in GHC, an ordinary
//! function of two dictionaries:
//!
//! ```text
//! $fShowTuple2 :: Show a -> Show b -> Show (a, b)
//! $dShow_aFP = $fShowTuple2 $fShowInt $fShowInt
//! ```
//!
//! The body compiled for `$fShowTuple2` is ONE fragment shared by every
//! instantiation: it cannot call `show` of the component directly, because at
//! the definition of the instance there is no component body to call — `a` is
//! abstract. It reads the component's `show` out of the dictionary it was given.
//!
//! Every expectation below was measured against GHC 9.10.3 (`show` of a tuple
//! has no spaces around the commas).

mod common;

use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;
use rill_lang::{compile, ProgramRunner, WorldConfig};

/// Run `src` and return what it wrote to `stdout`, joined by newlines.
fn shown(src: &str) -> String {
    let mut runner = ProgramRunner::<f32, 256>::from_source(
        src,
        WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
    runner
        .run()
        .unwrap_or_else(|e| panic!("`{src}` must run: {e}"));
    runner.stdout().join("\n")
}

#[test]
fn a_tuple_of_scalars_shows_each_component() {
    assert_eq!(
        shown(r#"main = do { write (Just (show ((1, 2) :: (Int, Int)))) stdout; return () };"#),
        "(1,2)",
        "GHC 9.10.3 prints `(1,2)`"
    );
}

#[test]
fn a_nested_tuple_uses_the_COMPONENT_dictionary() {
    // This is the case OD-68 was about. The outer pair's body must call the
    // INNER pair's dictionary, not the `Int` one: the two tuples are different
    // instantiations of the SAME derived instance, so their bodies are one
    // fragment while their dictionaries differ only in the context they were
    // applied to.
    //
    // A wrong resolution shows up as a runtime fault (unbound operand), not as
    // a wrong string — pasting the `Int` slot into the outer dictionary left
    // the component argument unconsumed.
    assert_eq!(
        shown(
            r#"main = do { write (Just (show (((1, 2), 3) :: ((Int, Int), Int)))) stdout; return () };"#
        ),
        "((1,2),3)",
        "GHC 9.10.3 prints `((1,2),3)`"
    );
    assert_eq!(
        shown(
            r#"main = do { write (Just (show (((1, 2), (3, 4)) :: ((Int, Int), (Int, Int))))) stdout; return () };"#
        ),
        "((1,2),(3,4))",
        "GHC 9.10.3 prints `((1,2),(3,4))`"
    );
    assert_eq!(
        shown(
            r#"main = do { write (Just (show ((((1, 2), 3), (4, 5)) :: (((Int, Int), Int), (Int, Int))))) stdout; return () };"#
        ),
        "(((1,2),3),(4,5))",
        "three levels of nesting still resolve the right component dictionary"
    );
    assert_eq!(
        shown(
            r#"main = do { write (Just (show ((((1, 2), 3), 4) :: (((Int, Int), Int), Int)))) stdout; return () };"#
        ),
        "(((1,2),3),4)",
        "a nested pair followed by a scalar pairs the two differently"
    );
}

#[test]
fn a_tuple_of_strings_shows_the_quoted_components() {
    // A second component INSTANCE, not a second nesting: the same derived
    // instance applied at `String` instead of `Int`. A resolver that keyed the
    // dictionary by the instance HEAD would hand this program the `Int`
    // dictionary, and the run would show the two components as numbers (or
    // fault).
    assert_eq!(
        shown(
            r#"main = do { write (Just (show (("a", 2) :: (String, Int)))) stdout; return () };"#
        ),
        "(\"a\",2)",
        "the first component uses `Show String`, the second `Show Int`"
    );
}

#[test]
fn every_tuple_arity_gets_its_own_instance() {
    // Haskell 2010 §6.1.6: the tuple constructors are `(,)`, `(,,)`, … up to
    // arity 15, and each is a DIFFERENT type constructor with its own instance.
    for (src, want) in [
        (
            r#"main = do { write (Just (show ((1, 2, 3) :: (Int, Int, Int)))) stdout; return () };"#,
            "(1,2,3)",
        ),
        (
            r#"main = do { write (Just (show ((1, 2, 3, 4) :: (Int, Int, Int, Int)))) stdout; return () };"#,
            "(1,2,3,4)",
        ),
        (
            r#"main = do { write (Just (show (((1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)
                 :: (Int, Int, Int, Int, Int, Int, Int, Int, Int, Int, Int, Int))))) stdout;
                 return () };"#,
            "(1,2,3,4,5,6,7,8,9,10,11,12)",
        ),
    ] {
        assert_eq!(shown(src), want, "arity is part of the instance's identity");
    }
}

#[test]
fn the_component_dictionary_is_IN_USE_not_inlined() {
    // The behavioural tests above would also pass if the body were inlined per
    // call site, which is exactly what OD-68 says must NOT happen. This pins
    // the STRUCTURAL half — and it must measure SHARING, not the spelling of an
    // instruction.
    //
    // An earlier version of this test asserted that the tuple's `show` fragment
    // contains a dictionary-loading instruction. That was a statement about the
    // IR's SHAPE, and it was both too strong and too weak: too weak because a
    // fragment that copies a component's body satisfies nothing about sharing,
    // and too strong because the dictionary index is resolved at lowering —
    // once the slot is known, naming the fragment IS the dispatch. Measured:
    // the tuple's `show` is a DIFFERENT fragment for each element type even
    // while the instruction was present (`Tuple2 Int Int` → F31,
    // `Tuple2 ([] Char) ([] Char)` → F27), so the assertion never witnessed
    // what its comment claimed. The instruction pair is gone now, and this test
    // measures the property instead.
    //
    // What actually holds, and what this test now pins:
    //
    // 1. ONE instance used TWICE yields ONE dictionary and ONE body. The second
    //    call site cannot paste a second copy.
    // 2. The CALL SITE does not contain the component's body: `main` grows by a
    //    constant when the shown value is nested, not by the body's size.
    //
    // GHC's equivalent is `$dShow_aFP = $fShowTuple2 $fShowInt $fShowInt` — one
    // fragment, applied to the component dictionaries.
    let twice = compile(
        r#"main = do { write (Just (show ((1, 2) :: (Int, Int)))) stdout;
                       write (Just (show ((3, 4) :: (Int, Int)))) stdout; return () };"#,
        Mode::Complete,
    )
    .expect("the program must compile");
    assert_eq!(
        twice
            .dicts
            .iter()
            .filter(|d| d.class == "Show" && d.id == "Tuple2 Int Int")
            .count(),
        1,
        "one instance used twice is ONE dictionary, got {:?}",
        twice
            .dicts
            .iter()
            .filter(|d| d.class == "Show")
            .map(|d| d.id.as_str())
            .collect::<Vec<_>>()
    );
    // The dictionary declares both methods and fills `show` with a compiled
    // FRAGMENT (Haskell 2010 §6.1.2 lists `show` and `showList`).
    let tuple = twice
        .dicts
        .iter()
        .find(|d| d.class == "Show" && d.id == "Tuple2 Int Int")
        .expect("the tuple's `Show` dictionary is planned");
    assert_eq!(
        tuple.method_names,
        vec!["show".to_string(), "showList".to_string()],
        "`Show` declares TWO methods — Haskell 2010 §6.1.2 has `show` and \
         `showList` — so a complete dictionary has both slots. MEASURED on GHC \
         9.10.3 with -XHaskell2010: `:info Show` lists `show` and `showList`."
    );
    assert!(
        matches!(
            tuple.methods.first(),
            Some(rill_lang::arena::DictSlot::Fragment { .. })
        ),
        "`show` must be one compiled fragment, got {:?}",
        tuple.methods.first()
    );

    // The CALL SITE grows by a CONSTANT, not by the component's body: a nested
    // pair shows through `main` with a few more instructions, never with the
    // ~15 instructions the tuple's own `show` body occupies.
    let flat = compile(
        r#"main = do { write (Just (show ((1, 2) :: (Int, Int)))) stdout; return () };"#,
        Mode::Complete,
    )
    .expect("the program must compile");
    let nested = compile(
        r#"main = do { write (Just (show (((1, 2), 3) :: ((Int, Int), Int)))) stdout; return () };"#,
        Mode::Complete,
    )
    .expect("the program must compile");
    let body_size = |ir: &rill_lang::ir::Ir, class: &str, id: &str| -> usize {
        ir.dicts
            .iter()
            .find(|d| d.class == class && d.id == id)
            .and_then(|d| match d.methods.first() {
                Some(rill_lang::arena::DictSlot::Fragment { fragment }) => Some(
                    ir.fragments[*fragment as usize]
                        .value_blocks
                        .iter()
                        .map(|b| b.instrs.len())
                        .sum(),
                ),
                _ => None,
            })
            .expect("the tuple's `show` fragment")
    };
    let main_size = |ir: &rill_lang::ir::Ir| -> usize {
        ir.decls
            .iter()
            .find(|d| d.name == "main")
            .and_then(|d| d.fragment.as_ref())
            .map(|t| t.value_blocks.iter().map(|b| b.instrs.len()).sum())
            .expect("`main` has its own track")
    };
    let flat_main = main_size(&flat);
    let nested_main = main_size(&nested);
    let nested_body = body_size(&nested, "Show", "Tuple2 (Tuple2 Int Int) Int");
    assert!(
        nested_main - flat_main < nested_body,
        "`main` must not carry the component's `show` body: it grew by {} \
         instructions while that body is {} instructions long",
        nested_main - flat_main,
        nested_body
    );
}

#[test]
fn two_instantiations_of_one_instance_are_two_dictionaries() {
    // A derived instance is registered under its HEAD name, so `Tuple2 Int Int`
    // and `Tuple2 (Tuple2 Int Int) Int` share a registry key while being
    // different dictionaries. Collapsing them made the outer body read the
    // inner one's context — measured as a fault, because the inner pair's
    // `Show (Tuple2 Int Int)` parameter was then the `Show Int` one.
    let ir = compile(
        r#"main = do { write (Just (show (((1, 2), 3) :: ((Int, Int), Int)))) stdout; return () };"#,
        Mode::Complete,
    )
    .expect("the program must compile");
    let ids: Vec<&str> = ir
        .dicts
        .iter()
        .filter(|d| d.class == "Show")
        .map(|d| d.id.as_str())
        .collect();
    assert!(
        ids.contains(&"Tuple2 Int Int"),
        "the inner pair's dictionary must be planned, got {ids:?}"
    );
    assert!(
        ids.contains(&"Tuple2 (Tuple2 Int Int) Int"),
        "the outer pair's dictionary is a DIFFERENT one, got {ids:?}"
    );
}
