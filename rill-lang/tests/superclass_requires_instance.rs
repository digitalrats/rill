//! A superclass instance is REQUIRED, never synthesised.
//!
//! Measured on GHC 9.10.3:
//!
//!     data Box a = Box a
//!     instance Monad Box where Box x >>= k = k x
//!     → No instance for 'Applicative Box'
//!       arising from the superclasses of an instance declaration
//!
//! and writing BOTH is accepted. So `instance Monad T` alone is an ERROR, and
//! rill must not derive `Applicative T`/`Functor T` on its own — two sources of
//! truth for one instance is what made the derived body reference `(>>=)` in a
//! context where the class variable is not a constructor (the `liftA2`
//! "argument type is not a constructor application" failure).

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

const TAIL: &str = "\nmain = do { write (Just \"ok\") stdout; return () };";

#[test]
fn a_monad_instance_without_applicative_is_rejected() {
    let src = [
        "data Box a = Box a;",
        TAIL,
        "instance Monad Box where { (>>=) bx k = case bx of { Box x -> k x }; }",
    ]
    .concat();
    let e = err(&src);
    assert!(
        !e.is_empty(),
        "GHC rejects `instance Monad Box` with no `Applicative Box` (superclasses)"
    );
    assert!(
        e.contains("Applicative") || e.contains("superclass"),
        "the diagnostic must name the missing superclass, got: {e}"
    );
}

#[test]
fn a_full_tower_is_accepted() {
    let src = [
        "data Box a = Box a;",
        TAIL,
        "instance Functor Box where { fmap g bx = case bx of { Box x -> Box (g x) }; }",
        "instance Applicative Box where { pure x = Box x; (<*>) bf bx = case bf of { Box g -> case bx of { Box x -> Box (g x) } }; }",
        "instance Monad Box where { (>>=) bx k = case bx of { Box x -> k x }; }",
    ]
    .concat();
    assert!(err(&src).is_empty(), "a complete tower must be accepted");
}

#[test]
fn an_applicative_instance_without_functor_is_rejected() {
    let src = [
        "data Box a = Box a;",
        TAIL,
        "instance Applicative Box where { pure x = Box x; (<*>) bf bx = case bf of { Box g -> case bx of { Box x -> Box (g x) } }; }",
    ]
    .concat();
    let e = err(&src);
    assert!(
        !e.is_empty(),
        "GHC rejects `instance Applicative Box` with no `Functor Box`"
    );
}

#[test]
fn the_prelude_tower_is_explicit_not_derived() {
    // Every instance in the registry must have a DECLARATION. Nothing is
    // synthesised, so `Applicative Maybe` exists only because the Prelude says so.
    use rill_lang::types::ty::TypeEnv;
    let env = TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    for c in ["Functor", "Applicative", "Monad"] {
        let from = env
            .module_named("lazy-prelude")
            .or_else(|| env.module_named("prelude"))
            .expect("the registry has a top prelude module");
        let mut ks: Vec<String> = env
            .instances_of(c, from)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        ks.sort();
        assert_eq!(
            ks,
            // `Vec<String>` order: `[` (0x5B) sorts AFTER the uppercase
            // letters, so the list constructor is last.
            vec!["IO", "Maybe", "ST", "STM", rill_lang::types::ty::LIST_TY],
            "`{c}` must have exactly the declared instances"
        );
    }
}
