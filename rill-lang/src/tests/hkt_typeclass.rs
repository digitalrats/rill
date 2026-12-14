//! Kind polymorphism: typeclasses over type constructors (`BumpF`/`MyFoldable`).
//!
//! The constructor classes are declared as `BumpF` and `MyFoldable`, never
//! `Functor`/`Foldable`: a module that imports the Prelude cannot also declare
//! those names — GHC 9.10.3 reports `Ambiguous occurrence` — and these tests
//! are about the KIND rule, not about colliding with the Prelude.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `src` (which must bind `probe` to the evaluated expression) and RUN
/// it once on the single-run value surface, returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn bump_over_maybe_matches() {
    let src = r"
        class BumpF f where { bump :: (a -> b) -> f a -> f b; }
        instance BumpF Maybe where { bump g m = case m of { Nothing -> Nothing; Just x -> Just (g x); }; }
        probe = case (bump (\x -> x + 1.0) (Just 1.0)) of { Nothing -> 0.0; Just x -> x; };
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 2.0);
}

#[test]
fn bump_over_list_is_compile_time_inlined() {
    let src = r"
        class BumpF f where { bump :: (a -> b) -> f a -> f b; }
        instance BumpF [] where { bump g xs = map g xs; }
        probe = length (bump (\x -> x * 2.0) [1.0, 2.0, 3.0, 4.0]);
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_int(&prog, &value, 4);
}

#[test]
fn kind_mismatch_is_compile_error() {
    // The dead `instance BumpF Tuple2` must be rejected by the KIND CHECK in
    // validate_instances: `BumpF` binds a `* -> *` constructor, `Tuple2` is
    // `* -> * -> *`. GHC's message is a kind mismatch, so the assertion pins
    // the KIND vocabulary rather than a bare arity count (an arity-worded
    // check would satisfy the older assertion without ever naming a kind).
    let src = r#"
        class BumpF f where { bump :: (a -> b) -> f a -> f b; }
        instance BumpF Tuple2 where { bump g p = p; }
        probe = 1.0;
    "#;
    let res = compile_eval::<f32, 256>(src, "probe", Mode::Realtime);
    let msg = format!("{}", res.err().expect("`BumpF Tuple2` must be rejected"));
    assert!(
        msg.contains("`BumpF` expects a type constructor of kind `* -> *`")
            && msg.contains("`Tuple2` has kind `* -> * -> *`"),
        "expected GHC's kind mismatch, got: {msg}"
    );
}

#[test]
fn parameterized_user_sum_instance_is_accepted() {
    // Haskell 2010 §4.1.1: `data Opt a = Some a | None` declares a type
    // constructor of kind `* -> *`, so `instance BumpF Opt` is a legal
    // instance. This test used to assert the opposite — a documented v1
    // restriction that existed only because user sums were left out of the
    // arity table (their monomorphic `Data(name, [])` pins could not unify with
    // the parameterized spelling). There is one constructor application shape
    // now, the arity table records the declaration's parameters, and the
    // instance is accepted and runs.
    let src = r#"
        class BumpF f where { bump :: (a -> b) -> f a -> f b; }
        data Opt a = Some a | None;
        instance BumpF Opt where {
            bump g o = case o of { Some x -> Some (g x); None -> None; };
        }
        probe = case bump (\ x -> x + 1.0) (Some 1.0) of { Some y -> y; None -> 0.0; };
    "#;
    let ir = compile_eval::<f32, 256>(src, "probe", Mode::Realtime)
        .expect("a parameterized user sum instance is a legal Haskell 2010 program");
    let mut world = WorldState::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(crate::ffi::ForeignRegistry::new()),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut world).unwrap();
    let r = world.result().unwrap();
    assert_double(&world, &world.arena().get(r).unwrap().clone(), 2.0);
}

#[test]
fn foldable_over_list() {
    let src = r"
        class MyFoldable f where { mfoldr :: (a -> b -> b) -> b -> f a -> b; }
        instance MyFoldable [] where { mfoldr f z xs = foldl (\acc -> \x -> f x acc) z xs; }
        probe = mfoldr (\a -> \b -> a + b) 0.0 [1.0, 2.0, 3.0];
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 6.0);
}

#[test]
fn bump_over_user_parameterized_data() {
    let src = r"
        data Box a = Box { value :: a };
        class BumpF f where { bump :: (a -> b) -> f a -> f b; }
        instance BumpF Box where { bump g b = Box { value = g b.value }; }
        probe = (bump (\x -> x * 10.0) (Box { value = 3.0 })).value;
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 30.0);
}
