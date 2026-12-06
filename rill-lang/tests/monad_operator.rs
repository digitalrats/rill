//! `(>>=)`, `(>>)` and `(*>)` per GHC 9.10.3 (the modern `base`, which the user
//! chose over the Haskell 2010 Report's narrower set).
//!
//! Measured:
//!
//!     class Functor f => Applicative f where
//!       pure   :: a -> f a
//!       (<*>)  :: f (a -> b) -> f a -> f b
//!       liftA2 :: (a -> b -> c) -> f a -> f b -> f c
//!       (*>)   :: f a -> f b -> f b        infixl 4
//!       (<*)   :: f a -> f b -> f a        infixl 4
//!       {-# MINIMAL pure, ((<*>) | liftA2) #-}
//!
//!     class Applicative m => Monad m where
//!       (>>=)  :: m a -> (a -> m b) -> m b
//!       (>>)   :: m a -> m b -> m b
//!       return :: a -> m a
//!       {-# MINIMAL (>>=) #-}
//!
//! and `bind` does not exist (`:t bind` → `Variable not in scope: bind`).

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

fn run(src: &str) -> String {
    use rill_lang::ffi::ForeignRegistry;
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

#[test]
fn bind_operator_applies_prefix() {
    // `show (Maybe a)` does not exist yet (OD-106), so the value is unpacked
    // with a `case` and printed as a number.
    assert_eq!(
        run("main = do { let { r = (>>=) (Just 1.0) (\\x -> Just x) }; write (Just (show (case r of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "1.0"
    );
}

#[test]
fn bind_operator_works_infix() {
    assert_eq!(
        run("main = do { let { r = (Just 1.0) >>= (\\x -> Just x) }; write (Just (show (case r of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "1.0"
    );
}

#[test]
fn then_operator_is_a_monad_method() {
    assert_eq!(
        run("main = do { let { r = (Just 1.0) >> (Just 2.0) }; write (Just (show (case r of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "2.0"
    );
}

#[test]
fn applicative_then_and_then_follow_the_defaults() {
    // `(*>)` keeps the right operand, `(<*)` the left — `infixl 4`.
    assert_eq!(
        run("main = do { let { r = (Just 1.0) *> (Just 2.0) }; write (Just (show (case r of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "2.0"
    );
    assert_eq!(
        run("main = do { let { r = (Just 1.0) <* (Just 2.0) }; write (Just (show (case r of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "1.0"
    );
}

#[test]
fn lift_a2_is_available() {
    assert_eq!(
        run("main = do { let { r = liftA2 (\\x -> \\y -> x + y) (Just 1.0) (Just 2.0) }; write (Just (show (case r of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "3.0"
    );
}

#[test]
fn a_do_block_still_sequences() {
    // `main` is `IO ()`, so ITS block sequences over `IO`; the `Maybe` block is a
    // separate binding. Both go through `(>>=)`.
    assert_eq!(
        run("m = do { x <- Just 1.0; y <- Just 2.0; Just (x + y) };\n\
             main = do { write (Just (show (case m of { Nothing -> 0.0; Just v -> v }))) stdout; return () };"),
        "3.0"
    );
}

#[test]
fn the_bind_name_is_not_a_method() {
    assert!(
        !err("z = bind;\nmain = do { write (Just \"ok\") stdout; return () };").is_empty(),
        "`bind` is not a Haskell name; the method is `(>>=)`"
    );
}

#[test]
fn the_ap_name_is_not_the_applicative_method() {
    // GHC's method is `(<*>)`; `ap` is a separate Monad-based function.
    assert!(
        !err("z = ap;\nmain = do { write (Just \"ok\") stdout; return () };").is_empty(),
        "`ap` is not the `Applicative` method name"
    );
}
