// Deep non-tail recursion through the runner: behavior parity guard for the
// `run_blocks` extraction (Task 1). This asserts the SAME result after the
// unified block-walker refactor — it is a parity check, not a stack-safety
// test (the trampoline is a deferred, separate step).
use rill_lang::ffi::ForeignRegistry;

#[test]
fn deep_non_tail_recursion_same_result() {
    // §9 makes `take`'s count an `Int` (`take :: Int -> [a] -> [a]`; GHC rejects
    // `take 3.0` with `No instance for Fractional Int`), and a user `take`
    // beside the Prelude's is `Ambiguous occurrence` — so §5.6.2's `hiding` is
    // required for the redefinition.
    let src = r#"{-# MODE complete #-}
import Prelude hiding (take, from);
take n xs = if n == 0 then [] else cons (case (head xs) of { Nothing -> 0.0; Just x -> x }) (take (n - 1) (tail xs));
from n = cons n (from (n + 1.0));
main = do { xs <- fromList (take 3 (from 10.0));
    ys <- toList xs;
    write (Just (foldl (\acc -> \x -> concat_string acc (show (x :: Double))) "" ys)) stdout;
    return () };
"#;
    let mut r = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap();
    r.run().unwrap();
    assert_eq!(r.stdout(), ["10.011.012.0"]);
}
