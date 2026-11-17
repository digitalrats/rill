//! `ValueTy::Thunk` is exactly `* -> *`: one argument type, one result type.
//!
//! Measured on GHC 9.10.3, a function type is unary (`(->) :: * -> * -> *`), and
//! a multi-argument function is a NEST of unary arrows. rill spelled it
//! `Thunk(Vec, Vec)`, which let one variant mean an arrow, a flat n-ary
//! function, a constant and "not known yet". These tests pin the binary shape.

use rill_lang::types::ty::TypeEnv;
use rill_lang::types::ValueTy;

/// A table for the scalar spellings these tests build. `Int`/`Double` are
/// declared data types (`data Int = I# Int#`), so their `ValueTy` is the
/// ordinary constructor application `Con(name, [])` and naming it needs a
/// table — the same one every other data type uses.
fn env() -> TypeEnv {
    TypeEnv::with_builtins()
}

#[test]
fn a_thunk_is_one_argument_and_one_result() {
    let t = ValueTy::thunk(ValueTy::int_ty(&env()), ValueTy::double_ty(&env()));
    let (a, r) = t.thunk_parts().expect("a thunk has parts");
    assert_eq!(a, &ValueTy::int_ty(&env()));
    assert_eq!(r, &ValueTy::double_ty(&env()));
}

#[test]
fn arity_is_nesting_not_a_length() {
    // `\x -> \y -> r` is ONE argument whose result is another one-argument
    // thunk. A flat two-argument form cannot be expressed, which is the point.
    let t = ValueTy::thunk(
        ValueTy::int_ty(&env()),
        ValueTy::thunk(ValueTy::double_ty(&env()), ValueTy::int_ty(&env())),
    );
    let (a, r) = t.thunk_parts().unwrap();
    assert_eq!(a, &ValueTy::int_ty(&env()));
    let (b, r2) = r.thunk_parts().expect("the result is itself an arrow");
    assert_eq!(b, &ValueTy::double_ty(&env()));
    assert_eq!(r2, &ValueTy::int_ty(&env()));
}

#[test]
fn an_unknown_type_is_a_var_not_a_sentinel_thunk() {
    // "Not known yet" is `Var` (GHC's `a` in `a -> a`), and a bare named
    // reference types as `Thunk(Var, Var)`. There is no empty-argument form:
    // the binary variant cannot express one.
    let t = ValueTy::thunk(ValueTy::Var(7), ValueTy::Var(7));
    let (a, r) = t.thunk_parts().expect("a bare reference is still an arrow");
    assert!(matches!(a, ValueTy::Var(_)));
    assert!(matches!(r, ValueTy::Var(_)));
}

#[test]
fn flattening_a_nested_arrow_yields_its_arguments_in_order() {
    let t = ValueTy::thunk(
        ValueTy::int_ty(&env()),
        ValueTy::thunk(ValueTy::double_ty(&env()), ValueTy::string_ty(&env())),
    );
    let (args, ret) = rill_lang::types::ty::flatten_thunk(&t);
    let e = env();
    let (want_a, want_b) = (ValueTy::int_ty(&e), ValueTy::double_ty(&e));
    assert_eq!(args, vec![&want_a, &want_b]);
    assert_eq!(ret, &ValueTy::string_ty(&env()));
}

#[test]
fn flattening_a_non_thunk_yields_no_arguments() {
    let e = env();
    let t = ValueTy::int_ty(&e);
    let (args, ret) = rill_lang::types::ty::flatten_thunk(&t);
    assert!(args.is_empty());
    assert_eq!(ret, &t);
}

// --- Review Focus: the behaviours the binary arrow must preserve -----------

#[test]
fn a_bare_named_reference_is_a_function_value() {
    // `main = double` yields a callable, not a constant.
    let w = rill_lang::compile_eval::<f32, 256>(
        "double x = x * 2.0;",
        "double",
        rill_lang::mode::Mode::Strict,
    );
    assert!(w.is_ok(), "a bare named reference must compile: {w:?}");
}

#[test]
fn a_partial_application_keeps_the_remaining_parameter() {
    // `g = f 1.0` of a two-parameter `f` is still a function: `g 2.0` is 3.
    let src = "f x y = x + y; g = f 1.0; main = g 2.0";
    assert!(
        rill_lang::compile_eval::<f32, 256>(src, "main", rill_lang::mode::Mode::Strict).is_ok(),
        "a partial application must stay callable"
    );
}

#[test]
fn a_surplus_constructor_argument_is_rejected() {
    // GHC: "Couldn't match expected type `t0 -> T Int` with actual type `T a1`"
    // — the surplus argument meets a non-function result.
    let src = "data T = J Int; main = J 1 2";
    assert!(
        rill_lang::compile_eval::<f32, 256>(src, "main", rill_lang::mode::Mode::Strict).is_err(),
        "a constructor applied to a surplus argument must not compile"
    );
}
