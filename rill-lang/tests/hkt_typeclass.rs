//! Kind polymorphism: typeclasses over type constructors (`BumpF`/`Foldable`).
//!
//! The constructor class is declared as `BumpF`, never `Functor`: a module
//! that imports the Prelude cannot also declare `Functor` — GHC 9.10.3
//! reports `Ambiguous occurrence` — and these tests are about the KIND rule,
//! not about colliding with the Prelude.
pub mod common;

use common::*;
use rill_lang::compile_eval;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;

/// Compile `src` (which must bind `main` to the evaluated expression) and RUN
/// it once on the single-run value surface, returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn bump_over_maybe_matches() {
    let src = r"
        typeclass BumpF f where { bump: (a -> b) -> f a -> f b; }
        instance BumpF Maybe where { bump g m = case m of { Nothing -> Nothing; Just x -> Just (g x); }; }
        main = case (bump (\x -> x + 1.0) (Just 1.0)) of { Nothing -> 0.0; Just x -> x; };
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Double(2.0)
    );
}

#[test]
fn bump_over_list_is_compile_time_inlined() {
    let src = r"
        typeclass BumpF f where { bump: (a -> b) -> f a -> f b; }
        instance BumpF List where { bump g xs = map g xs; }
        main = length (bump (\x -> x * 2.0) [1.0, 2.0, 3.0, 4.0]);
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Int(4)
    );
}

#[test]
fn kind_mismatch_is_compile_error() {
    // The dead `instance BumpF Tuple2` must be rejected by the KIND CHECK in
    // validate_instances: `BumpF` binds a `* -> *` constructor, `Tuple2` is
    // `* -> * -> *`. GHC's message is a kind mismatch, so the assertion pins
    // the KIND vocabulary rather than a bare arity count (an arity-worded
    // check would satisfy the older assertion without ever naming a kind).
    let src = r#"
        typeclass BumpF f where { bump: (a -> b) -> f a -> f b; }
        instance BumpF Tuple2 where { bump g p = p; }
        main = 1.0;
    "#;
    let res = compile_eval::<f32, 256>(src, "main", Mode::Strict);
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
        typeclass BumpF f where { bump: (a -> b) -> f a -> f b; }
        data Opt a = Some a | None;
        instance BumpF Opt where {
            bump g o = case o of { Some x -> Some (g x); None -> None; };
        }
        main = case bump (\ x -> x + 1.0) (Some 1.0) of { Some y -> y; None -> 0.0; };
    "#;
    let ir = compile_eval::<f32, 256>(src, "main", Mode::Strict)
        .expect("a parameterized user sum instance is a legal Haskell 2010 program");
    let mut world = WorldState::<f32, 256>::new(rill_lang::program::WorldConfig {
        ffi: Some(rill_lang::ffi::ForeignRegistry::new()),
        ..Default::default()
    });
    rill_lang::test_eval(&ir, &mut world).unwrap();
    let r = world.result().unwrap();
    assert_eq!(
        world.arena().get(r).unwrap(),
        &rill_lang::arena::Value::Double(2.0)
    );
}

#[test]
fn foldable_over_list() {
    let src = r"
        typeclass Foldable f where { foldr: (a -> b -> b) -> b -> f a -> b; }
        instance Foldable List where { foldr f z xs = fold f z xs; }
        main = foldr (\a -> \b -> a + b) 0.0 [1.0, 2.0, 3.0];
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Double(6.0)
    );
}

#[test]
fn bump_over_user_parameterized_data() {
    let src = r"
        data Box a = Box { value: a };
        typeclass BumpF f where { bump: (a -> b) -> f a -> f b; }
        instance BumpF Box where { bump g b = Box { value: g b.value }; }
        main = (bump (\x -> x * 10.0) (Box { value: 3.0 })).value;
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Double(30.0)
    );
}
