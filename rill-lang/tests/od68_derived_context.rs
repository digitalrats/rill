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
    // the STRUCTURAL half: the tuple's dictionary holds a COMPILED FRAGMENT as
    // its `show` slot, and that one fragment reads a dictionary by index
    // instead of carrying a copy of a component's code.
    //
    // One fragment serves every instantiation, because the dictionary index it
    // reads is resolved once, when the fragment is compiled — not written into
    // the code per call site.
    let ir = compile(
        r#"main = do { write (Just (show ((1, 2) :: (Int, Int)))) stdout; return () };"#,
        Mode::Complete,
    )
    .expect("the program must compile");
    let tuple = ir
        .dicts
        .iter()
        .find(|d| d.class == "Show" && d.id.starts_with("Tuple2 "))
        .unwrap_or_else(|| {
            panic!(
                "the tuple's `Show` dictionary must be in the plan, got {:?}",
                ir.dicts
                    .iter()
                    .map(|d| format!("{} {}", d.class, d.id))
                    .collect::<Vec<_>>()
            )
        });
    assert_eq!(
        tuple.method_names,
        vec!["show".to_string(), "showList".to_string()],
        "`Show` declares TWO methods — Haskell 2010 §6.1.2 has `show` and \
         `showList` — so a complete dictionary has both slots. MEASURED on GHC \
         9.10.3 with -XHaskell2010: `:info Show` lists `show` and `showList`."
    );
    let fragment = tuple
        .methods
        .get(0)
        .map(|slot| match slot {
            rill_lang::arena::DictSlot::Fragment { fragment, .. } => *fragment as usize,
            other => panic!("`show` must be one compiled fragment, got {other:?}"),
        })
        .unwrap_or_else(|| panic!("`show` must fill the first dictionary slot"));
    // The fragment READS A DICTIONARY: that read is what makes it the same code
    // for every instantiation, rather than a copy of the component's body.
    let reads_dict = ir.fragments[fragment].value_blocks.iter().any(|b| {
        b.instrs.iter().any(|i| {
            matches!(
                i,
                rill_lang::ValueInstr::ValueLoadDict { .. }
                    | rill_lang::ValueInstr::ValueLoadDictSlot { .. }
            )
        })
    });
    assert!(
        reads_dict,
        "the tuple's `show` fragment must load the component's dictionary, \
         not inline its body"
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
