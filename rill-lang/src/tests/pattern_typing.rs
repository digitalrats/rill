//! THE PATTERN RULE, as one test.
//!
//! Haskell 2010 §4.3.2 defines what an instance head MEANS:
//!
//! > the instance declaration must be of the form `C (T u1 … uk)` where
//! > `u1 … uk` are DISTINCT type variables
//!
//! so `instance Sz a => Sz [a]` binds the pattern variable `a` to the ELEMENT
//! type, and `Sz [Int]` is `Sz` applied at `[Int]` with `a := Int`.
//!
//! What a METHOD's declared pattern means follows §6.1.2's own spelling: a
//! method declared `[a] -> T` takes A LIST WHOSE ELEMENTS HAVE TYPE `a`, where
//! `a` is the CLASS VARIABLE. It is not a second, weaker binding: `[a]` is the
//! constructor applied to the class variable, so `g ([1] :: [Int])` solves
//! `a := Int` and selects the instance at `Int`.
//!
//! MEASURED on GHC 9.10.3 `-XHaskell2010` (`probe/`), RUN not just compiled:
//!
//! ```text
//! instance Sz Int      where { sz _ = "sz-Int";  szL _ = "szL-Int"  }
//! instance Sz a => Sz [a] where { sz xs = "sz-list(" ++ szL xs ++ ")"; szL _ = "szL-list" }
//!
//! sz  ([1] :: [Int])   ==  "sz-list(szL-Int)"
//! szL ([1] :: [Int])   ==  "szL-Int"
//! ```
//!
//! Two things follow, and this file pins BOTH because getting either wrong is
//! what made nested rendering render one level too deep:
//!
//! * `sz`'s argument inside `Sz [a]` is `[a]` (the instance type), so `xs ::
//!   [Int]` and the body may pass it straight to `szL`;
//! * `szL`'s type is `[a] -> String` with `a` the CLASS variable, so the same
//!   `[Int]` selects the instance at `Int` — NOT at `[Int]`.
//!
//! The second point is the surprising one, and it is why a nested `show` MUST
//! go `show [[Int]]` → element `[Int]` → `showList [Int]` → element `Int` → `show
//! Int`: every `[a]` in a declaration strips exactly one level on the way in.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::mode::Mode;

/// Two methods over one parameter, whose declared patterns differ in whether
/// they strip a level: `sz :: a -> String` (no) and `szL :: [a] -> String` (yes).
const PROBE: &str = r#"
class Sz a where {
    sz  :: a -> String;
    szL :: [a] -> String;
}
instance Sz Int where {
    sz  _ = "sz-Int";
    szL _ = "szL-Int";
}
"#;

/// Compile `decls` and evaluate `expr`, strict, returning the rendered String.
fn run(decls: &str, expr: &str) -> String {
    let mut world = crate::tests::common::eval(&format!("{PROBE}\n{decls}"), expr)
        .unwrap_or_else(|e| panic!("must compile and run: {e}\ndecls:\n{decls}"));
    let v = world.result().expect("the run produced no result");
    world
        .test_text_of(v)
        .unwrap_or_else(|| panic!("the result is not a String (a [Char] cons chain)"))
}

/// `sz`'s declared `a -> String` inside `instance Sz [a]` is the INSTANCE type,
/// so its argument is `[a]` and it can hand that straight to `szL`.
///
/// GHC: `sz ([1] :: [Int])` is `"sz-list(szL-Int)"` — the OUTER method is the
/// `Sz [Int]` one, and the `szL` it calls is the `Sz Int` one.
#[test]
fn a_plain_variable_pattern_takes_the_instance_type() {
    let decls = r#"
instance Sz a => Sz [a] where {
    sz xs = "sz-list(" ++ (szL xs ++ ")");
    szL _ = "szL-list";
}
"#;
    assert_eq!(
        run(decls, "sz ([1] :: [Int])"),
        "sz-list(szL-Int)",
        "`sz :: a -> String` at `Sz [Int]` takes `[Int]`; the `szL` it calls is \
         selected at `Int`, because `[a]` there applies to the CLASS variable \
         (GHC 9.10.3 prints exactly this)"
    );
}

/// The discriminating case: `szL`'s declared `[a] -> String` where `a` is the
/// class variable means the argument's ELEMENT is `a`, so `szL ([1] :: [Int])`
/// selects the instance at `Int` — not at `[Int]`.
///
/// GHC: `szL ([1] :: [Int])` is `"szL-Int"`, NOT `"szL-list"`.
#[test]
fn a_list_pattern_selects_the_instance_at_the_element() {
    let decls = r#"
instance Sz a => Sz [a] where {
    sz _ = "sz-list";
    szL _ = "szL-list";
}
"#;
    assert_eq!(
        run(decls, "szL ([1] :: [Int])"),
        "szL-Int",
        "`szL :: [a] -> String` states a list WHOSE ELEMENTS have type `a`, so \
         `[Int]` solves `a := Int` and selects `Sz Int` (GHC 9.10.3: \"szL-Int\")"
    );
}

/// Rendering one level of nesting: `Show [[Integer]]` must reach the scalar.
/// This is the case whose failure first exposed the missing pattern rule.
#[test]
fn nested_rendering_reaches_the_scalar() {
    let expr = "show ([[1, 2], [3]] :: [[Integer]])";
    let mut world = crate::tests::common::eval("", expr)
        .unwrap_or_else(|e| panic!("must compile and run: {e}"));
    let v = world.result().expect("the run produced no result");
    assert_eq!(
        world.test_text_of(v).as_deref(),
        Some("[[1,2],[3]]"),
        "`Show [[Integer]]` renders its elements through `Show [Integer]`, and \
         those through `Show Integer` — each `[a]` in a declaration strips one \
         level on the way in (GHC 9.10.3: {expr} is \"[[1,2],[3]]\")"
    );
}

/// The same rule at three levels, under BOTH evaluation policies: a pattern is
/// a typing question, so the answer cannot depend on laziness.
#[test]
fn three_levels_agree_under_both_policies() {
    let expr = "show ([[[1]]] :: [[[Integer]]])";
    for mode in [Mode::RelaxedRT, Mode::Complete] {
        let mut world = crate::tests::common::eval_mode::<256>(
            "",
            expr,
            crate::ffi::ForeignRegistry::new(),
            mode,
        )
        .unwrap_or_else(|e| panic!("must compile and run under {mode:?}: {e}"));
        let v = world.result().expect("the run produced no result");
        assert_eq!(
            world.test_text_of(v).as_deref(),
            Some("[[[1]]]"),
            "three `[a]` patterns strip three levels (mode: {mode:?})"
        );
    }
}
