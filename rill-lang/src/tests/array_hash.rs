//! GHC-representation arrays: hidden unlifted `Array#`/`MutableArray#` kinds
//! and unboxed tuple values (compiler-only; `#` stays rejected in source).

use crate::types::ty::{TypeEnv, ValueTy};

#[test]
fn hash_names_are_not_writable_in_source() {
    for (why, src) in [
        (
            "Array# type",
            "module Test where\nx :: Array# Int;\nx = x;\nprobe = 0.0;",
        ),
        (
            "MutableArray# type",
            "module Test where\nx :: MutableArray# Int Int;\nx = x;\nprobe = 0.0;",
        ),
        ("Array# value", "module Test where\nprobe = Array# 1;\n"),
    ] {
        let err = lex_parse_infer(src);
        assert!(err.is_some(), "{why}: must be rejected (lexer rejects `#`)");
    }
}

fn lex_parse_infer(src: &str) -> Option<crate::CompileError> {
    let toks = match crate::lexer::tokenize(src) {
        Ok(t) => t,
        Err(e) => return Some(e),
    };
    let mut prog = match crate::parser::parse(&toks, src.as_bytes()) {
        Ok(p) => p,
        Err(e) => return Some(e),
    };
    if let Err(e) =
        crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
    {
        return Some(e);
    }
    crate::types::infer::infer_module(&prog, crate::mode::Mode::Complete).err()
}

#[test]
fn hash_kinds_are_unlifted_and_hidden() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    let array = env.kind_of("Array#").expect("Array# kind");
    assert_eq!(array.arity(), 1, "Array# takes one type argument");
    assert!(!array.is_lifted(), "Array# is unlifted");
    let marray = env.kind_of("MutableArray#").expect("MutableArray# kind");
    assert_eq!(marray.arity(), 2, "MutableArray# takes s and a");
    assert!(!marray.is_lifted(), "MutableArray# is unlifted");
}

#[test]
fn unboxed_tuple_values_are_unlifted_and_distinguished() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    let int_t = ValueTy::int_ty(&env);
    let t1 = ValueTy::UnboxedTuple1(Box::new(int_t.clone()));
    let t2 = ValueTy::UnboxedTuple2(Box::new(int_t.clone()), Box::new(int_t.clone()));
    assert!(env.is_unlifted_ty(&t1), "unboxed 1-tuple is unlifted");
    assert!(env.is_unlifted_ty(&t2), "unboxed 2-tuple is unlifted");
    assert!(!env.is_unlifted_ty(&int_t), "Int is lifted");
    // An unlifted tuple cannot occupy a lifted type-variable slot: the
    // registry's levity query says so for the tuple shapes.
    assert_ne!(t1, t2, "arities are distinct types");
}

#[test]
fn unboxed_tuple_values_round_trip_in_the_arena() {
    use crate::arena::{Arena, Value};
    let mut a: Arena<Value<f32>> = Arena::with_capacity(16);
    let x = a.alloc(Value::IntHash(7)).unwrap();
    let y = a.alloc(Value::DoubleHash(2.0)).unwrap();
    let t2 = a.alloc(Value::UnboxedTuple2(x, y)).unwrap();
    assert_eq!(a.live(), 3, "tuple + two components are live slots");
    // A copy shares the components (owned refs are copied by the arena).
    let t2_copy = a.copy(t2).unwrap();
    a.drop_ref(t2_copy);
    assert_eq!(a.live(), 3, "dropping the copy leaves the original intact");
    match a.get(t2).cloned() {
        Some(Value::UnboxedTuple2(_, _)) => {}
        other => panic!("expected an unboxed 2-tuple, got {other:?}"),
    }
    let t1 = a.alloc(Value::UnboxedTuple1(x)).unwrap();
    let t3 = a.alloc(Value::UnboxedTuple3(x, y, x)).unwrap();
    assert_eq!(a.live(), 5, "three tuple values are live");
    a.drop_ref(t1);
    a.drop_ref(t3);
}

#[test]
fn hash_array_values_carry_their_region() {
    use crate::arena::{Arena, Value};
    let mut a: Arena<Value<f32>> = Arena::with_capacity(16);
    let e = a.alloc(Value::IntHash(1)).unwrap();
    let imm = a.alloc(Value::ArrayHash { elems: vec![e] }).unwrap();
    let mutv = a
        .alloc(Value::MutableArrayHash {
            elems: vec![e],
            region: 3,
        })
        .unwrap();
    assert_eq!(a.live(), 3);
    match a.get(imm).cloned() {
        Some(Value::ArrayHash { elems }) => assert_eq!(elems.len(), 1),
        other => panic!("expected ArrayHash, got {other:?}"),
    }
    match a.get(mutv).cloned() {
        Some(Value::MutableArrayHash { elems, region }) => {
            assert_eq!((elems.len(), region), (1, 3));
        }
        other => panic!("expected MutableArrayHash, got {other:?}"),
    }
    a.drop_ref(imm);
    a.drop_ref(mutv);
}
