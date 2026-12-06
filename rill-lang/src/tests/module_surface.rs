//! Name resolution follows each module's SURFACE (Haskell 2010 §5.2), while
//! INSTANCES stay transitive over the whole import chain (§5.4).
//!
//! The two rules are different on purpose, and the report states them in
//! different sections for that reason:
//!
//!   §5.2 — "If the export list is omitted, all values, types and classes
//!   DEFINED in the module are exported, but NOT those that are imported."
//!
//!   §5.4 — "Instance declarations cannot be explicitly named on import or
//!   export lists. All instances in scope within a module are always exported
//!   and any import brings all instances in from the imported module."
//!
//! MEASURED on GHC 9.10.3 with four probe modules before this was written:
//!   * `module A where; import Compiler` does NOT re-export `Compiler`'s names
//!     (`Main`: `Data constructor not in scope: Exported`);
//!   * `module A (Exported(..), aVal) where` DOES;
//!   * `module A (module Compiler) where` re-exports everything;
//!   * `import OnlyInst ()` against `module OnlyInst () where` plus
//!     `instance Show T` DOES supply the instance (`T42`), and the same program
//!     without that import is `No instance for 'Show T'`.
//!
//! MEASURED on this branch: `__show_int 1` COMPILES in a user program, because
//! the chain `Main -> lazy-prelude -> prelude -> primitives -> Compiler` is
//! followed transitively. That is the defect these tests pin.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::mode::Mode;
use common::*;

/// A compiler-owned name is NOT part of any surface a user module can see.
///
/// `__show_int` is declared by `Compiler`; the prelude's `Show Int` instance
/// calls it, so the module must stay reachable to the prelude — but §5.2 does
/// not re-export an import, so a user program must not name it.
#[test]
#[ignore = "deferred: unreachability of hidden-module names is OD-159's module-scoping work"]
fn a_compiler_owned_name_is_not_visible_to_a_program() {
    for expr in ["__show_int 1", "__show_double 1.0", "__show_integer 1"] {
        let got = crate::compile_eval::<f32, 256>("", expr, Mode::Complete);
        assert!(
            got.is_err(),
            "`{expr}` names a `Compiler` declaration: §5.2 exports what a module \
             DEFINES, never what it imports, so the prelude cannot re-export it \
             and a program must not reach it"
        );
    }
}

/// The same rule for a REPRESENTATION name: `IS`/`IP`/`IN` are constructors of
/// `Integer`, and their payload is unlifted.
///
/// GHC under `-XHaskell2010` answers `Data constructor not in scope`; the
/// spelling is reachable only through an explicit `import GHC.Exts` together
/// with `-XMagicHash`. rill has no such switch, so the names must not resolve.
#[test]
#[ignore = "deferred: unreachability of hidden-module names is OD-159's module-scoping work"]
fn a_representation_constructor_is_not_visible_to_a_program() {
    // The assertion is on WHICH error, not on "an error": `IS 42` is already
    // ill-typed (its payload is the unlifted `Int#`), so a bare `is_err` would
    // pass while the NAME was still resolving. Measured before this: `IS 42`
    // answered `cannot unify a lifted type with the unlifted type `Int#`` —
    // i.e. resolution SUCCEEDED and typing refused, which is not what GHC does
    // (`Data constructor not in scope`).
    for expr in ["IS 42", "IP 42", "IN 42"] {
        let err = crate::compile_eval::<f32, 256>("", expr, Mode::Complete)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("unknown identifier") || err.contains("not in scope"),
            "`{expr}` must not RESOLVE: a representation constructor is reachable \
             in GHC only through `GHC.Exts` + `-XMagicHash`, and rill rejects the \
             payload anyway, so a type error here hides the visibility defect. \
             Got: {err}"
        );
    }
}

/// An INSTANCE from a module that exports NOTHING still applies — §5.4.
///
/// This is the control for the two tests above: whatever closes the `Compiler`
/// NAMES must not close its INSTANCES. `show` of an `Int` reaches
/// `Show Int`'s body, which calls `__show_int` — so the instance path must keep
/// working across the same chain.
#[test]
fn an_instance_stays_transitive_over_the_import_chain() {
    let world = eval("", r#"show (1 :: Int)"#).expect("`show (1 :: Int)` must compile");
    assert_eq!(
        out_text(&world),
        "1",
        "§5.4 keeps instances transitive: the body of `Show Int` lives in the \
         prelude and calls a `Compiler` primitive"
    );
}
