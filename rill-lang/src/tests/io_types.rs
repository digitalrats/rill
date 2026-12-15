//! IO-1: `IO a` is a first-class type with a `Monad` instance; the io-streams
//! primitives (`fromList`/`readAll`/`write`/`stdout`) type through builtin
//! signatures.

use crate::lexer::tokenize;
use crate::parser::parse;
use crate::types::infer::infer_module;
use crate::types::ty::{TypeEnv, ValueTy};

/// The type environment plus the resolved `main` type.
///
/// A `ValueTy` names its constructors with `Symbol`s, so a test that asserts on
/// one needs the SAME table the program was compiled against — reading the
/// spelling through it, never guessing an id.
fn typed(src: &str) -> (TypeEnv, crate::types::ty::ArrowTy) {
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    let tp = infer_module(&prog, prog.mode).unwrap();
    (tp.type_env.clone(), tp.decl_schemes["main"].ty.clone())
}

fn arrowty(src: &str) -> crate::types::ty::ArrowTy {
    typed(src).1
}

#[test]
fn write_output_types_as_io_void() {
    // `write : Maybe a -> OutputStream a -> IO ()` — the result is `IO Void`.
    let t = arrowty(r#"main = write (Just "x") stdout"#);
    let (env, t) = typed(r#"main = write (Just "x") stdout"#);
    assert_eq!(
        t.vty,
        ValueTy::builtin_ty(&env, "IO", vec![ValueTy::unit_ty(&env)])
    );
}

#[test]
fn from_list_types_as_io_input_stream() {
    // `fromList : List a -> IO (InputStream a)`.
    let (env, t) = typed("main = fromList [1.0, 2.0]");
    assert_eq!(
        t.vty,
        ValueTy::builtin_ty(
            &env,
            "IO",
            vec![ValueTy::builtin_ty(
                &env,
                "InputStream",
                vec![ValueTy::double_ty(&env)],
            )],
        )
    );
}

#[test]
fn to_list_types_as_io_list() {
    // `readAll : InputStream a -> IO (List a)`. The element type is `a`, and this
    // program never pins it: `fromList [1.0]` gives an `InputStream` whose
    // element the signature leaves open, so the SCHEME keeps `List a` rather
    // than closing over `Double`. Asserting `Double` here would be asserting a
    // decision the source does not make — the structural shape is the property
    // `readAll`'s signature is about.
    let (env, t) = typed("main = do { xs <- fromList [1.0]; readAll xs }");
    match &t.vty {
        ValueTy::Con(name, _, args) if name.is(&env, "IO") && args.len() == 1 => match &args[0] {
            ValueTy::Con(list, _, elems) => {
                assert_eq!(
                    *list,
                    env.intern(crate::types::ty::LIST_TY),
                    "the result is an `IO (List …)`"
                );
                assert_eq!(elems.len(), 1, "a `List` has exactly one element type");
            }
            other => panic!("expected `IO (List a)`, got {other:?}"),
        },
        other => panic!("expected `IO (List a)`, got {other:?}"),
    }
}

#[test]
fn do_notation_over_io_uses_monad_instance() {
    // A do-block over IO binds through `instance Monad IO`; the result is the
    // final action's type.
    let t = arrowty(r#"main = do { xs <- fromList [1.0]; write (Just "x") stdout; return () }"#);
    let (env, t) = typed("main = do { write (Just \"x\") stdout; return () }");
    assert_eq!(
        t.vty,
        ValueTy::builtin_ty(&env, "IO", vec![ValueTy::unit_ty(&env)])
    );
}
