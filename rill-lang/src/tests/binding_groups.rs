//! `NonRec`/`Rec` binding groups — GHC Core's split, computed from the call
//! graph the type checker already builds.
//!
//! The distinction decides WHERE a body is compiled: a `NonRec` body may be put
//! in place of every reference, while a `Rec` body must live in ONE shared cell
//! that its own self-reference reads. Lowering had no such answer, so every
//! reference re-lowered the body — measured, `Data.Foldable`'s `foldlOverList`
//! was compiled 1320 times in one program until the compiler aborted with
//! `stack overflow`.
//!
//! These tests pin the ANSWER, not the mechanism: a body that names itself is
//! `Rec`, one that does not is `NonRec`, and a mutual pair is `Rec` on both
//! sides. The real Prelude is checked too, because that is where the measured
//! overflow came from.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::types::infer::{binding_groups, BindingGroup};

/// Group the bindings of a source module.
fn groups_of(src: &str) -> std::collections::HashMap<String, BindingGroup> {
    let prog = crate::parser::parse(&crate::lexer::tokenize(src).unwrap(), src.as_bytes()).unwrap();
    binding_groups(&prog.decls)
}

/// GHC Core's `NonRec`: the body never names the binding, so it can be put in
/// place of every reference.
#[test]
fn a_body_that_does_not_name_itself_is_nonrec() {
    let g = groups_of("pairup a b = a + b;");
    assert_eq!(g.get("pairup"), Some(&BindingGroup::NonRec), "{g:?}");
}

/// A direct self-call is a one-node cycle: `f x = f x`.
#[test]
fn a_self_call_is_rec() {
    let g = groups_of("selfrec xs = case xs of { [] -> 0; y : ys -> 1 + selfrec ys };");
    assert_eq!(g.get("selfrec"), Some(&BindingGroup::Rec), "{g:?}");
}

/// GHC Core's `Rec` is a GROUP: `a` and `b` that call each other are both Rec,
/// and neither is NonRec.
#[test]
fn a_mutual_pair_is_rec_on_both_sides() {
    let g = groups_of("mutA x = mutB x; mutB x = mutA x;");
    assert_eq!(g.get("mutA"), Some(&BindingGroup::Rec), "{g:?}");
    assert_eq!(g.get("mutB"), Some(&BindingGroup::Rec), "{g:?}");
}

/// A chain that does NOT close is `NonRec` throughout: `f` calls `g`, `g` does
/// not call back.
#[test]
fn an_open_chain_is_nonrec_throughout() {
    let g = groups_of("f x = g x; g y = y + 1.0;");
    assert_eq!(g.get("f"), Some(&BindingGroup::NonRec), "{g:?}");
    assert_eq!(g.get("g"), Some(&BindingGroup::NonRec), "{g:?}");
}

/// The three recursive list folds of `Data.Foldable` are exactly the bodies that
/// overflowed the compiler. They are `Rec`; every other body there is not.
#[test]
fn the_recursive_list_folds_of_data_foldable_are_rec() {
    use crate::types::ty::TypeEnv;
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let id = env.module_named("Data.Foldable").expect("Data.Foldable");
    let g = binding_groups(env.own_bodies(id));
    let mut rec: Vec<&str> = g
        .iter()
        .filter(|(_, v)| **v == BindingGroup::Rec)
        .map(|(n, _)| n.as_str())
        .collect();
    rec.sort_unstable();
    assert_eq!(
        rec,
        vec!["foldlOverList", "foldrListOnly", "foldrOverList"],
        "the recursive folds are the bodies that overflowed; {g:?}"
    );
}
