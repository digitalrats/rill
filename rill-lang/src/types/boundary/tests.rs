//! The boundary representation: does it make two independently-numbered units
//! composable?
//!
//! The claim under test is narrow and falsifiable: a type minted in one unit,
//! with that unit's table DROPPED, can be reconstructed in a second unit's
//! table and still unify with what the second unit minted itself.
//!
//! The control case is the point of the whole experiment: the SAME two types
//! compared WITHOUT the round trip must FAIL. Without that control, a passing
//! test would only prove that two tables happen to agree.

use crate::error::Span;
use crate::types::boundary::{export_ty, import_ty, BoundTy};
use crate::types::symbol::Interner;
use crate::types::ty::{Subst, TypeEnv, ValueTy};

/// A unit's own view: a table plus the types it mints in it.
struct Unit {
    names: Interner,
}

impl Unit {
    fn new() -> Unit {
        Unit {
            names: Interner::new(),
        }
    }

    /// Mint `Pair Double Double` in THIS unit's numbering.
    fn pair_of_double(&self) -> ValueTy {
        let d = || ValueTy::Con(self.names.intern("Double"), 0, vec![]);
        ValueTy::Con(self.names.intern("Pair"), 0, vec![d(), d()])
    }
}

fn unify(a: &ValueTy, b: &ValueTy) -> Result<(), String> {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let mut subst = Subst::default();
    crate::types::unify::unify_value(&env, a, b, &mut subst, Span::new(0, 0))
        .map(|_| ())
        .map_err(|e| format!("{e}"))
}

#[test]
fn two_units_disagree_on_numbers() {
    // Two tables that mint unrelated names first cannot agree by accident.
    let a = Unit::new();
    let b = Unit::new();
    for unrelated in ["Zeta", "Yotta", "Xiph"] {
        b.names.intern(unrelated);
    }
    let pa = a.names.intern("Pair");
    let pb = b.names.intern("Pair");
    assert_ne!(
        pa.id(),
        pb.id(),
        "the fixture is useless unless the two tables disagree on `Pair`"
    );
}

#[test]
fn control_without_the_boundary_types_do_not_unify() {
    // The reason the boundary exists: a bare id from one table means nothing
    // in another.
    let a = Unit::new();
    let b = Unit::new();
    for unrelated in ["Zeta", "Yotta", "Xiph"] {
        b.names.intern(unrelated);
    }
    assert!(
        unify(&a.pair_of_double(), &b.pair_of_double()).is_err(),
        "two tables' ids must NOT unify — otherwise the experiment proves nothing"
    );
}

#[test]
fn export_carries_no_symbol() {
    let a = Unit::new();
    let exported = export_ty(&a.pair_of_double(), &a.names);
    assert_eq!(
        exported,
        BoundTy::Named {
            name: "Pair".into(),
            args: vec![
                BoundTy::Named {
                    name: "Double".into(),
                    args: vec![]
                },
                BoundTy::Named {
                    name: "Double".into(),
                    args: vec![]
                },
            ],
        },
        "the boundary type is pure spelling plus structure"
    );
    assert_eq!(exported.render(), "Pair Double Double");
}

#[test]
fn import_into_a_fresh_table_unifies() {
    // The claim: with the sender's table GONE, the receiver reconstructs the
    // type in its own numbering and the two agree.
    let a = Unit::new();
    let exported = export_ty(&a.pair_of_double(), &a.names);
    drop(a); // the sender is gone; only the boundary type survives

    let b = Unit::new();
    for unrelated in ["Zeta", "Yotta", "Xiph"] {
        b.names.intern(unrelated);
    }
    let reconstructed = import_ty(&exported, &b.names);
    assert!(
        unify(&reconstructed, &b.pair_of_double()).is_ok(),
        "a type carried by spelling must unify with the receiver's own"
    );
}

#[test]
fn round_trip_is_stable() {
    let a = Unit::new();
    let original = a.pair_of_double();
    let exported = export_ty(&original, &a.names);
    let back = import_ty(&exported, &a.names);
    assert_eq!(
        export_ty(&back, &a.names),
        exported,
        "exporting a type that was just imported must give the same boundary type"
    );
}

#[test]
fn arrows_and_variables_cross() {
    // `a -> a` carries a variable (bound within the definition) and an arrow.
    let a = Unit::new();
    let ty = ValueTy::Thunk(
        Box::new(ValueTy::Var(3)),
        Box::new(ValueTy::Con(a.names.intern("Pair"), 0, vec![])),
    );
    let exported = export_ty(&ty, &a.names);
    assert_eq!(
        exported,
        BoundTy::Arrow(
            Box::new(BoundTy::Var(3)),
            Box::new(BoundTy::Named {
                name: "Pair".into(),
                args: vec![]
            })
        ),
        "a variable keeps its id; a name loses its number"
    );

    let b = Unit::new();
    let back = import_ty(&exported, &b.names);
    assert_eq!(
        export_ty(&back, &b.names),
        exported,
        "the round trip through a different table is still a fixed point"
    );
}

/// EVERY type crosses a boundary by NAME now — there is no leaf spelling left.
///
/// `Int`/`Double` are `data` declarations, `()` is `data () = ()`, and
/// `String` is `type String = [Char]`. A table-free leaf would be a second
/// spelling of a type that already has one.
#[test]
fn every_type_crosses_by_name() {
    let a = Unit::new();
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    for ty in [
        ValueTy::string_ty(&env),
        ValueTy::int_ty(&env),
        ValueTy::unit_ty(&env),
    ] {
        assert!(
            matches!(export_ty(&ty, &a.names), BoundTy::Named { .. }),
            "every type carries its name across a boundary, got {:?}",
            export_ty(&ty, &a.names)
        );
    }
}

#[test]
fn equal_spellings_from_different_tables_are_the_same_type() {
    // This is the semantic claim: identity across a boundary is the NAME, so
    // two units that both speak of `Pair` agree, whatever their numbering.
    let a = Unit::new();
    let b = Unit::new();
    for unrelated in ["Zeta", "Yotta", "Xiph"] {
        b.names.intern(unrelated);
    }
    assert_eq!(
        export_ty(&a.pair_of_double(), &a.names),
        export_ty(&b.pair_of_double(), &b.names),
        "same spelling + same structure = same boundary type"
    );
}

#[test]
fn round_trip_in_one_table_is_identity() {
    // CRITICAL for interpreting the experiment: in a SINGLE table, export then
    // import gives back exactly the same symbols, because `intern`/`name_of`
    // are inverses. So applying the boundary primitive IN PLACE proves
    // nothing — the meaningful test needs TWO tables, as
    // `import_into_a_fresh_table_unifies` does.
    let a = Unit::new();
    let original = a.pair_of_double();
    let back = import_ty(&export_ty(&original, &a.names), &a.names);
    assert_eq!(
        original, back,
        "one table round-trips to identity — in-place use is vacuous"
    );
}
