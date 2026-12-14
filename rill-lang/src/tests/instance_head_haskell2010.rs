//! Haskell 2010 §4.3.2's instance-head rule, asserted one form at a time.
//!
//! Every row below is a MEASUREMENT on GHC 9.10.3 with `-XHaskell2010` as the
//! only flag set:
//!
//! ```text
//! ghc -XHaskell2010 -fno-code FILE.hs
//! ```
//!
//! A head must be `(T a1 … an)` where `T` is a type constructor that is not a
//! synonym and `a1 … an` are DISTINCT TYPE VARIABLES. GHC's own diagnostics:
//!
//! * `All instance types must be of the form (T a1 ... an) where a1 ... an are
//!   distinct type variables` — a concrete argument or a repeated variable;
//! * `All instance types must be of the form (T t1 ... tn) where T is not a
//!   synonym` — `String` and friends;
//! * `Expecting one more argument to '[]'` / `Expected kind '* -> *'` — the two
//!   kind directions.
//!
//! Accepting any of these "because it is probably what was meant" is the
//! divergence this suite exists to prevent, so each case asserts the OUTCOME,
//! not merely that some error appeared.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::types::ty::TypeEnv;
use common::*;

/// The diagnostic for an instance head, or `Ok(())` when the head is legal.
fn head_of(class: &str, head: &str) -> Result<(), String> {
    // One class declaration line per shape; `{{`/`}}` are literal braces in a
    // format string. The instance body is EMPTY (`where { }`), so nothing but
    // the head itself can fail.
    // NOTE: rill spells the class declaration `class`, not Haskell 2010's
    // reserved `class` (§2.4, §4.3.1) — recorded as a separate open defect in
    // the gap list (OD-138). This suite tests the HEAD rule, so it uses
    // the spelling the parser currently accepts rather than failing for an
    // unrelated reason.
    let decls = [
        "class Size0 a where { size0 :: a -> Int; }",
        "class Wrap1 f where { wrap1 :: f a -> Int; }",
    ]
    .join("\n");
    // A real synonym, so the "T must not be a synonym" rule is tested on an
    // alias the registry actually has. `String` cannot serve: rill models it as
    // a primitive leaf rather than `type String = [Char]` (OD-139).
    let src = format!("{decls}\ntype Alias0 = Int;\ninstance {class} {head} where {{ }};");
    match eval(&src, "1.0") {
        Ok(_) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn a_head_over_a_zero_arity_constructor_is_legal() {
    // GHC: `instance M0 Int`, `instance M0 ()` both compile.
    for head in ["Int", "()", "Double"] {
        assert!(
            head_of("Size0", head).is_ok(),
            "`instance Size0 {head}` must be legal: {:?}",
            head_of("Size0", head)
        );
    }
}

#[test]
fn a_head_over_distinct_variables_is_legal() {
    // GHC: `instance M0 [a]`, `M0 (a, b)`, `M0 (a -> b)`, `M0 (Maybe a)`,
    // `M0 (a, b, c)` all compile.
    for head in ["[a]", "(a, b)", "(a -> b)", "(Maybe a)", "(a, b, c)"] {
        assert!(
            head_of("Size0", head).is_ok(),
            "`instance Size0 {head}` must be legal: {:?}",
            head_of("Size0", head)
        );
    }
}

#[test]
fn a_higher_kinded_class_takes_a_bare_constructor() {
    // GHC: `instance M1 Maybe`, `instance M1 (Either a)` compile; the class
    // variable is `* -> *`, so a bare constructor IS the saturated head.
    for head in ["Maybe", "(Either a)"] {
        assert!(
            head_of("Wrap1", head).is_ok(),
            "`instance Wrap1 {head}` must be legal: {:?}",
            head_of("Wrap1", head)
        );
    }
}

#[test]
fn a_concrete_argument_in_the_head_is_rejected() {
    // GHC: `All instance types must be of the form (T a1 ... an) where a1 ... an
    // are distinct type variables` — a type argument is not a variable.
    for head in ["[Int]", "(Maybe Int)", "(a, Int)"] {
        let err = head_of("Size0", head).expect_err(&format!("`instance Size0 {head}` is illegal"));
        assert!(
            err.contains("not a type variable"),
            "the rejection of `{head}` must name the rule, got: {err}"
        );
    }
}

#[test]
fn a_repeated_variable_in_the_head_is_rejected() {
    // GHC rejects `instance M0 (a, a)` and `M0 (a -> a)`: the variables must be
    // DISTINCT.
    for head in ["(a, a)", "(a -> a)"] {
        let err = head_of("Size0", head).expect_err(&format!("`instance Size0 {head}` is illegal"));
        assert!(
            err.contains("distinct") || err.contains("more than once"),
            "the rejection of `{head}` must name the distinctness rule, got: {err}"
        );
    }
}

#[test]
fn a_synonym_headed_head_is_rejected() {
    // GHC: `instance M0 String` is `All instance types must be of the form
    // (T t1 ... tn) where T is not a synonym` (hint: TypeSynonymInstances).
    let err =
        head_of("Size0", "Alias0").expect_err("`Alias0` is a synonym, so its head is illegal");
    assert!(
        err.contains("synonym"),
        "the rejection must say the constructor is a synonym, got: {err}"
    );
}

#[test]
fn a_variable_headed_head_is_rejected() {
    // GHC: `instance C a` and `instance C (f a)` are `Illegal instance
    // declaration` — a head's type constructor may not be a variable.
    for (class, head) in [("Size0", "a"), ("Size0", "(f a)"), ("Wrap1", "f")] {
        let err = head_of(class, head).expect_err(&format!(
            "`instance {class} {head}` is illegal in Haskell 2010"
        ));
        assert!(
            err.contains("type variable"),
            "the rejection of `{head}` must say the constructor is a variable, got: {err}"
        );
    }
}

#[test]
fn the_kind_of_head_and_class_must_agree() {
    // The two directions, both measured:
    //   `instance Monoid []`    → `Expecting one more argument to '[]'`
    //   `instance Functor [a]`  → `Expected kind '* -> *', but '[a]' has kind '*'`
    let err = head_of("Size0", "[]").expect_err("`[]` is `* -> *`, `Size0` wants `*`");
    assert!(
        err.contains("kind") || err.contains("expecting a type"),
        "`instance Size0 []` must be a kind error, got: {err}"
    );
    let err = head_of("Wrap1", "[a]").expect_err("`[a]` is `*`, `Wrap1` wants `* -> *`");
    assert!(
        err.contains("kind"),
        "`instance Wrap1 [a]` must be a kind error, got: {err}"
    );
}

#[test]
fn the_registry_holds_only_heads_the_standard_allows() {
    // The prelude is held to the same rule as a program: building the default
    // environment runs every prelude head through the check, so a legal
    // environment is itself evidence. This asserts the two heads the standard's
    // §6.1.5 and Data.Ix require are present in their LEGAL spelling.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let from = env
        .module_named("Prelude")
        .expect("the prelude is registered");
    // `instance Monoid [a]` — saturated, because `Monoid`'s variable is `*`.
    assert!(
        env.instance_of("Monoid", "[]", from).is_some(),
        "the prelude must declare `instance Monoid [a]` (keyed by the constructor)"
    );
    // `instance Functor []` — bare, because `Functor`'s variable is `* -> *`.
    assert!(
        env.instance_of("Functor", "[]", from).is_some(),
        "the prelude must declare `instance Functor []`"
    );
}
