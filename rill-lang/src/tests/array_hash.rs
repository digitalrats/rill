//! GHC-representation arrays: hidden unlifted `Array#`/`MutableArray#` kinds
//! and unboxed tuple values (compiler-only; `#` stays rejected in source).

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::types::ty::{TypeEnv, ValueTy};
use crate::vm::Vm as WorldState;
use common::*;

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

/// Compile `expr` with `import Data.Array` and run it through the legacy
/// value surface, returning the live world and the result value.
fn run_array_expr(expr: &str) -> (WorldState<f32, 256>, Value) {
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_importing_with(&["Data.Array"], "", expr, ffi)
        .unwrap_or_else(|e| panic!("array program failed: {e}\nexpr: {expr}"));
    let r = prog.result().expect("result");
    let v = prog.arena().get(r).expect("result resolves").clone();
    (prog, v)
}

/// The four GHC fields of an `Array` value: `l, u, n, Array#` refs.
fn array_fields(prog: &mut WorldState<f32, 256>, v: &Value) -> (i64, i64, i64, Vec<f64>) {
    let fields = match v {
        Value::Sum(0, fields) => fields.clone(),
        other => panic!("expected Array constructor Sum(0, ..), got {other:?}"),
    };
    assert_eq!(fields.len(), 4, "Array has GHC's four fields");
    let read_int = |prog: &mut WorldState<f32, 256>, r| {
        let r = prog.test_force(r);
        let f = prog.arena().get(r).and_then(|v| match v {
            Value::Sum(_, fs) => fs.first().copied(),
            _ => None,
        });
        let f = prog.test_force(f.expect("Int field"));
        match prog.arena().get(f) {
            Some(Value::IntHash(i)) => *i,
            other => panic!("expected Int field, got {other:?}"),
        }
    };
    let lo = read_int(prog, fields[0]);
    let hi = read_int(prog, fields[1]);
    let n = read_int(prog, fields[2]);
    let hash_ref = prog.test_force(fields[3]);
    let raw = match prog.arena().get(hash_ref) {
        Some(Value::ArrayHash { elems }) => elems.clone(),
        other => panic!("expected ArrayHash payload, got {other:?}"),
    };
    let elems = raw
        .iter()
        .map(|&r| {
            let r = prog.test_force(r);
            let v = prog.arena().get(r).expect("element resolves");
            un_double_hash(&prog.arena(), r)
                .or_else(|| match v {
                    Value::Sum(_, fs) if !fs.is_empty() => un_double_hash(&prog.arena(), fs[0]),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("expected Double element, got {v:?}"))
        })
        .collect();
    (lo, hi, n, elems)
}

/// `un_double_hash` helper: the payload of a lifted or unlifted Double.
fn un_double_hash(arena: &crate::arena::Arena<Value>, r: crate::arena::ArenaRef) -> Option<f64> {
    match arena.get(r)? {
        Value::DoubleHash(f) => Some(*f),
        Value::Sum(_, fs) => fs.first().and_then(|&p| match arena.get(p) {
            Some(Value::DoubleHash(f)) => Some(*f),
            _ => None,
        }),
        _ => None,
    }
}

#[test]
fn ghc_shape_array_constructor_exposes_bounds_size_and_arrayhash() {
    let (mut prog, v) = run_array_expr("listArray ((0, 2)) [10.0, 20.0, 30.0]");
    let (lo, hi, n, elems) = array_fields(&mut prog, &v);
    assert_eq!((lo, hi, n), (0, 2, 3));
    assert_eq!(elems, vec![10.0, 20.0, 30.0]);
}

#[test]
fn hidden_array_primitives_work_through_data_array_surface() {
    let src = "runSTArray (do { a <- newArray ((0, 2)) 1.0; writeArray a 1 5.0; modifyArray a 2 (\\x -> x + 2.0); return a })";
    let (mut prog, v) = run_array_expr(src);
    let (lo, hi, n, elems) = array_fields(&mut prog, &v);
    assert_eq!((lo, hi, n), (0, 2, 3));
    assert_eq!(elems, vec![1.0, 5.0, 3.0]);
}

#[test]
fn flat_array_primitives_are_unreachable_from_programs() {
    for expr in [
        "arrayFromList ((0, 2)) [1.0, 2.0]",
        "arrayBounds (listArray ((0, 1)) [1.0, 2.0])",
        "newArrayFlat ((0, 1)) 2 0.0",
        "readArrayFlat",
        "getBounds",
    ] {
        let ffi = ForeignRegistry::<f32>::new();
        let err = eval_importing_with(&["Data.Array"], "", expr, ffi)
            .err()
            .unwrap_or_else(|| panic!("flat primitive `{expr}` must not be reachable"));
        let msg = err.to_string();
        assert!(
            msg.contains("unknown") || msg.contains("not in scope"),
            "expected unknown-name error for `{expr}`, got: {msg}"
        );
    }
}

#[test]
fn hash_array_primitives_are_not_nameable_from_programs() {
    for expr in [
        "__new_array 2 0.0",
        "__read_array",
        "__write_array",
        "__index_array",
        "__unsafe_freeze_array",
        "__unsafe_thaw_array",
        "__sizeof_array",
        "__sizeof_mutable_array",
    ] {
        let err = lex_parse_infer(&format!(
            "module Test where\nimport Data.Array;\nprobe = {expr};"
        ));
        assert!(
            err.is_some(),
            "hidden primitive `{expr}` must not be in scope"
        );
    }
}
