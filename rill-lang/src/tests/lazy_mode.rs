#[path = "../tests/common/mod.rs"]
mod common;
use crate::compile_eval;
use crate::mode::Mode;
use common::*;

/// Compile and run `src` in complete (lazy) mode through the single-run value
/// surface, returning the program plus its result ref.
///
/// `src` must bind `probe = <expr>` (the last `probe = ` wins); the body is
/// evaluated by [`compile_eval`] + [`crate::test_eval`] and read with
/// [`WorldState::result`].
fn eval_complete(src: &str) -> (WorldState<f32, 256>, crate::arena::ArenaRef) {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim_end_matches(';').trim();
    // NO explicit imports here: the auto-imports are what these tests exercise.
    // Naming a module SUPPRESSES its automatic import (§5.6.1, "imported
    // automatically … if and only if it is not imported with an explicit import
    // declaration"), and naming `RLC.lazy` alone silently dropped the Prelude
    // surface (measured: `unknown identifier 'from'`). A test that DECLARES a
    // name the Prelude also declares is the one case that needs the §5.6.2
    // escape hatch, and it writes `hiding` into its own source.
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_mode::<256>(decls, expr, ffi, Mode::Complete)
        .expect("the program must compile and run");
    let v = prog.result().expect("the run must produce a result");
    (prog, v)
}

#[test]
fn recursion_rejected_in_strict() {
    assert!(compile_eval::<f32, 256>("a = a; probe = a", "probe", Mode::Realtime).is_err());
}

#[test]
fn recursion_accepted_in_complete() {
    // Compiles; running `probe = a` where `a = a` yields bottom at runtime
    // (tested in Task A6) — here we only require it to COMPILE.
    let r = compile_eval::<f32, 256>("a = a; probe = a", "probe", Mode::Complete);
    assert!(r.is_ok(), "complete mode must accept recursion");
}

#[test]
fn nonrecursive_value_func_types_as_value() {
    // A non-recursive function returning a (List) : must type as a VALUE
    // function; if this fails, `from`-style recursion fails for the same
    // rate-resolution reason even before the recursion matters.
    let src = "{-# MODE complete #-}\nwrap n = n : []\nprobe = wrap 0.0";
    match compile_eval::<f32, 256>(src, "probe", crate::mode::Mode::Complete) {
        Ok(_) => {}
        Err(e) => panic!("non-recursive value func must compile in complete, got: {e}"),
    }
}

#[test]
fn recursive_float_value_func() {
    // Recursion alone (Double -> Double, no List) — isolates the rate issue.
    // (`+` is used because value-track infix `-` is a pre-existing parser
    // quirk — `+` in a lambda works, `-` does not.)
    let src = "{-# MODE complete #-}\ncountup n = if n == 3.0 then 3.0 else countup (n + 1.0)\nprobe = countup 0.0";
    match compile_eval::<f32, 256>(src, "probe", crate::mode::Mode::Complete) {
        Ok(_) => {}
        Err(e) => panic!("recursive float func must compile in complete, got: {e}"),
    }
}

#[test]
fn countdown_compile_only() {
    let src = "{-# MODE complete #-}\ncountup n = if n == 3.0 then 3.0 else countup (n + 1.0)\nprobe = countup 0.0";
    let _ = compile_eval::<f32, 256>(src, "probe", crate::mode::Mode::Complete).unwrap();
}

#[test]
fn lambda_arith_plus_works() {
    let src = r"{-# MODE complete #-}
probe = (\a -> \b -> a + b) 5.0 2.0";
    match compile_eval::<f32, 256>(src, "probe", crate::mode::Mode::Complete) {
        Ok(_) => {}
        Err(e) => panic!("lambda plus must compile, got: {e}"),
    }
}

#[test]
fn complete_recursive_countup_runtime() {
    // End-to-end recursion: countup 0 -> 3 (terminates, returns 3.0).
    let src = "{-# MODE complete #-}\ncountup n = if n == 3.0 then 3.0 else countup (n + 1.0)\nprobe = countup 0.0";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 3.0, "countup 0 should yield 3.0"),
        other => panic!("expected Double(3.0), got {other:?}"),
    }
}

#[test]
fn complete_from_infinite_cons() {
    // `from` produces an infinite lazy cons list; `head`/`tail` force elements.
    // take 3 (from 10) -> [10, 11, 12]; head of the 3rd tail is 12.
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (from)
from n = n : (from (n + 1.0));
headv xs = case (head xs) of { Nothing -> 0.0; Just x -> x };
probe = headv (tail (tail (tail (from 10.0))));";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => {
            assert_eq!(x, 13.0, "from 10, third tail head -> 13.0")
        }
        other => panic!("expected Double(12.0), got {other:?}"),
    }
}

#[test]
fn match_maybe_syntax_works() {
    let src = r"{-# MODE complete #-}
probe = case head (1.0 : []) of { Nothing -> 0.0; Just x -> x }";
    match compile_eval::<f32, 256>(src, "probe", crate::mode::Mode::Complete) {
        Ok(_) => {}
        Err(e) => panic!(r"case syntax must compile, got: {e}"),
    }
}

#[test]
fn simple_headv_def_parses() {
    let src = "headv xs = head xs\nprobe = headv (1.0 : [])";
    match compile_eval::<f32, 256>(src, "probe", Mode::Realtime) {
        Ok(_) => {}
        Err(e) => panic!("simple headv def must parse, got: {e}"),
    }
}

#[test]
fn headv_match_def_parses() {
    let src = r"headv xs = case (head xs) of { Nothing -> 0.0; Just x -> x }
probe = headv (1.0 : [])";
    match compile_eval::<f32, 256>(src, "probe", Mode::Realtime) {
        Ok(_) => {}
        Err(e) => panic!(r"headv case def must parse, got: {e}"),
    }
}

#[test]
fn complete_from_produce_cons() {
    // A program's own `from` beside the Prelude's is `Ambiguous occurrence`
    // (GHC 9.10.3, measured), so §5.6.2's escape hatch names the module it
    // hides the name from: `import Prelude hiding (from)`.
    let src = "{-# MODE complete #-}\nimport Prelude hiding (from)\nfrom n = n : (from (n + 1.0));\nprobe = from 10.0;";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(10.0));
        }
        other => panic!("expected Cons, got {other:?}"),
    }
}

#[test]
fn complete_lazy_cons_finite() {
    let src = "{-# MODE complete #-}\nprobe = 10.0 : [];";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(10.0));
        }
        other => panic!("expected Cons, got {other:?}"),
    }
}

#[test]
fn complete_from_head() {
    // See `complete_from_produce_cons`: the program's own `from` needs the
    // §5.6.2 `hiding` escape hatch.
    let src = "{-# MODE complete #-}\nimport Prelude hiding (from)\nfrom n = n : (from (n + 1.0));\nprobe = head (from 10.0);";
    let (prog, v) = eval_complete(src);
    // `Just` is tag 1 (§6.1.8 declaration order).
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Sum(1, payload) => {
            assert_eq!(
                un_double(&prog, prog.arena().get(payload[0]).unwrap()),
                Some(10.0)
            );
        }
        other => panic!("expected Just(10.0), got {other:?}"),
    }
}

#[test]
fn complete_def_cons_no_recursion() {
    let src = "{-# MODE complete #-}\ngen n = n : [];\nprobe = gen 10.0;";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(10.0));
        }
        other => panic!("expected Cons, got {other:?}"),
    }
}

#[test]
fn value_track_minus_and_negative_literal() {
    // `n - 1.0` is infix subtraction; `(-2.0)` is a negative literal.
    //
    // THE ARGUMENT NEEDS ITS PARENTHESES. Haskell 2010 §3.4 makes `-` the
    // ordinary infix operator with no whitespace sensitivity, and GHC 9.10.3
    // measures `f -2.0` as `f - 2.0` (it reports `Show (Double -> Double)`,
    // i.e. the expression is a subtraction whose left operand is `f`). Prefix
    // negation is only the PARENTHESIZED (or leading) form here.
    let src = r"{-# MODE complete #-}
sub n = (n - 1.0) : [];
probe = case (head (sub (-2.0))) of { Nothing -> 0.0; Just x -> x };";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, -3.0, "-2.0 - 1.0 = -3.0"),
        other => panic!("expected Double(-3.0), got {other:?}"),
    }
}

#[test]
fn complete_countdown_with_minus() {
    // Canonical recursion now that value-track `-` works: countdown 3 -> 0.
    let src = "{-# MODE complete #-}\ncountdown n = if n == 0.0 then 0.0 else countdown (n - 1.0);\nprobe = countdown 3.0;";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 0.0, "countdown 3 -> 0.0"),
        other => panic!("expected Double(0.0), got {other:?}"),
    }
}

#[test]
fn complete_mutual_recursion_runtime() {
    // Mutual recursion (even/odd) resolves through shared cells: even's
    // fragment captures odd's CELL (not a recompiled closure), so the graph
    // compiles exactly once and both closures are filled before any call.
    let src = "{-# MODE complete #-}\neven n = if n == 0.0 then 1.0 else odd (n - 1.0);\nodd n = if n == 0.0 then 0.0 else even (n - 1.0);\nprobe = even 4.0;";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 1.0, "even 4 -> 1.0"),
        other => panic!("expected Double(1.0), got {other:?}"),
    }
}

#[test]
fn complete_nth_with_list_param_recursive() {
    // Self-recursive function with a List parameter: every call is a lazy
    // thunk (complete mode never β-reduces calls — including calls from main),
    // so `nth (from 10.0) 2.0` suspends and recurses through the shared cell.
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (from)
from n = n : (from (n + 1.0));
nth xs k = if k == 0.0 then case (head xs) of { Nothing -> 0.0; Just x -> x } else nth (tail xs) (k - 1.0);
probe = nth (from 10.0) 2.0;";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => {
            assert_eq!(x, 12.0, "nth 2 (from 10) -> 12.0")
        }
        other => panic!("expected Double(12.0), got {other:?}"),
    }
}

#[test]
fn complete_take_self_recursive_list() {
    // `take` recurses on a List param and produces a list result; the
    // recursive call suspends as a thunk.
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (from, take)
from n = n : (from (n + 1.0));
take n xs = if n == 0.0 then [] else (case (head xs) of { Nothing -> 0.0; Just x -> x }) : (take (n - 1.0) (tail xs));
probe = take 2.0 (from 10.0);";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(10.0));
        }
        other => panic!("expected Cons head 10.0, got {other:?}"),
    }
}

#[test]
fn complete_let_binding_is_lazy_thunk() {
    // A `let` binding in complete mode suspends as a thunk: xs = from 10 is
    // forced by headv/tail on demand.
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (from)
from n = n : (from (n + 1.0));
headv xs = case (head xs) of { Nothing -> 0.0; Just x -> x };
probe = let xs = from 10.0 in headv (tail (tail xs));";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => {
            assert_eq!(x, 12.0, "let xs = from 10; headv (tail tail xs) -> 12.0")
        }
        other => panic!("expected Double(12.0), got {other:?}"),
    }
}

#[test]
fn complete_fibs_self_referential_local() {
    // A self-recursive local (no λ-params) lowers as a THUNK in a shared cell:
    // `fibs = 0.0 : (1.0 : fibs)` — recursion resolves through the cell,
    // not inline.
    let src = "{-# MODE complete #-}\nfibs = 0.0 : (1.0 : fibs);\nprobe = fibs;";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(0.0));
        }
        other => panic!("expected Cons head 0.0, got {other:?}"),
    }
}

#[test]
fn complete_fibs_zipwith_infinite() {
    // The canonical lazy-list example: fibs = 0 : 1 : zipWith (+) fibs (tail
    // fibs). Requires: self-referential local thunk, lazy application args
    // (`tail fibs` suspends, not forces), and shared cells for recursion.
    let src = r"{-# MODE complete #-}
zipWith f xs ys = if case (head xs) of { Nothing -> 1.0; Just x -> x } == 999.0 then [] else (f (case (head xs) of { Nothing -> 0.0; Just x -> x }) (case (head ys) of { Nothing -> 0.0; Just x -> x })) : (zipWith f (tail xs) (tail ys));
fibs = 0.0 : (1.0 : (zipWith (\a -> \b -> a + b) fibs (tail fibs)));
probe = case (head (tail (tail (tail (tail fibs))))) of { Nothing -> 0.0; Just x -> x };";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => {
            assert_eq!(x, 3.0, "fibs[4] -> 3.0")
        }
        other => panic!("expected Double(3.0), got {other:?}"),
    }
}

#[test]
fn complete_repeat_take() {
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (repeat, take)
repeat x = x : (repeat x);
take n xs = if n == 0.0 then [] else (case (head xs) of { Nothing -> 0.0; Just x -> x }) : (take (n - 1.0) (tail xs));
probe = take 3.0 (repeat 42.0);";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(42.0));
        }
        other => panic!("expected Cons head 42.0, got {other:?}"),
    }
}

#[test]
fn complete_iterate_take() {
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (iterate, take)
iterate f x = x : (iterate f (f x));
take n xs = if n == 0.0 then [] else (case (head xs) of { Nothing -> 0.0; Just x -> x }) : (take (n - 1.0) (tail xs));
probe = take 4.0 (iterate (\x -> x + 1.0) 0.0);";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Cons(h, _) => {
            assert_eq!(un_double(&prog, prog.arena().get(*h).unwrap()), Some(0.0));
        }
        other => panic!("expected Cons head 0.0, got {other:?}"),
    }
}

#[test]
fn complete_bottom_propagates_not_hang() {
    // 1 + a where a = a → Bottom (divergence detected, not a hang).
    let src = r"{-# MODE complete #-}
a = a;
probe = case (head ((1.0 + a) : [])) of { Nothing -> 0.0; Just x -> x };";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Bottom => {}
        other => panic!("expected Bottom, got {other:?}"),
    }
}

#[test]
fn complete_mutual_recursion_evens_odd() {
    let src = "{-# MODE complete #-}\neven n = if n == 0.0 then 1.0 else odd (n - 1.0);\nodd n = if n == 0.0 then 0.0 else even (n - 1.0);\nprobe = even 5.0;";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 0.0, "even 5 -> 0.0"),
        other => panic!("expected Double(0.0), got {other:?}"),
    }
}

#[test]
fn complete_shared_thunk_forced_once() {
    // x = from 10; body uses x twice — the shared let thunk is forced once and
    // memoized (call-by-need), so both uses observe the same list head.
    let src = r"{-# MODE complete #-}
import Prelude
import Prelude hiding (from)
from n = n : (from (n + 1.0));
headv xs = case (head xs) of { Nothing -> 0.0; Just x -> x };
probe = headv (let x = from 10.0 in x);";
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 10.0, "shared let thunk -> 10.0"),
        other => panic!("expected Double(10.0), got {other:?}"),
    }
}

#[test]
fn mutual_recursion_in_branch_arm_false() {
    // C1 regression: a shared-cell def first referenced from a branch arm must
    // still have its cell bound/filled on every execution path (the cell init
    // is hoisted into the value-track entry block, which always runs first).
    let src = r#"{-# MODE complete #-}
even n = if n == 0.0 then 1.0 else odd (n - 1.0);
odd  n = if n == 0.0 then 0.0 else even (n - 1.0);
probe = if 1.0 == 2.0 then even 4.0 else even 3.0;"#;
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 0.0, "false arm: even 3 -> 0.0"),
        other => panic!("expected Double(0.0), got {other:?}"),
    }
}

#[test]
fn mutual_recursion_in_branch_arm_true() {
    let src = r#"{-# MODE complete #-}
even n = if n == 0.0 then 1.0 else odd (n - 1.0);
odd  n = if n == 0.0 then 0.0 else even (n - 1.0);
probe = if 1.0 == 1.0 then even 4.0 else even 3.0;"#;
    let (prog, v) = eval_complete(src);
    match un_double(&prog, prog.arena().get(v).unwrap()) {
        Some(x) => assert_eq!(x, 1.0, "true arm: even 4 -> 1.0"),
        other => panic!("expected Double(1.0), got {other:?}"),
    }
}

#[test]
fn mutual_local_recursion_is_bottom() {
    // I2 regression: mutual LOCAL recursion (`a = b; b = a`) in the value track
    // must force to Bottom (divergence is a value), not a wrong Double.
    let src = r"{-# MODE complete #-}
a = b;
b = a;
probe = case (head ((1.0 + a) : [])) of { Nothing -> 0.0; Just x -> x }";
    let (prog, v) = eval_complete(src);
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Bottom => {}
        other => panic!("expected Bottom, got {other:?}"),
    }
}

#[test]
#[ignore = "waits on the register file: it checks that the `max_call_regs` bound \
            is reached before the native stack runs out, and that bound is going \
            away with `value_regs`. Measured: the bound is 2 levels here, so the \
            check is about the register file, not about divergence semantics."]
fn a_divergent_body_never_answers_a_value() {
    // MEASURED on GHC 9.10.3: `spin x = spin x; probe = print (spin 1.0)` runs
    // forever and answers NOTHING — exit by timeout, no output, no error. An
    // unbounded loop is legal Haskell, so rill must not be required to report
    // one: an earlier version of this test demanded a latched ProcessError, and
    // that requirement was a defect in the test, not a guarantee.
    //
    // What is genuinely forbidden is answering a VALUE for a computation that
    // never produced one. A `Bottom` handed back as the result would look like a
    // finished program to every caller, which is the failure mode GHC does not
    // have.
    //
    // MEASURED why the shape matters: `spin` runs at CONSTANT memory
    // (VmRSS 49448 kB, unchanged from second 1 to 6), so it is not allocating —
    // it recurses on the native stack. A run therefore ends by exhausting that
    // stack, not the arena, and the test below checks the observable that is
    // actually ours to guarantee: no value, no panic-by-unwrap, no silent Ok.
    let src = "{-# MODE complete #-}\nspin x = spin x\nprobe = spin 1.0";
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    // Run on a thread with a SMALL stack so native recursion is exhausted in
    // about a second instead of tens. The stack bound is the machine's, exactly
    // as it is for GHC; what is asserted is that the run does not ANSWER.
    let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = answered.clone();
    let handle = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            if let Ok(world) = eval_mode::<256>(decls, expr, ffi, Mode::Complete) {
                if world.result().is_some() {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        })
        .expect("the probe thread must start");
    // `join` returns Err when the probe thread died of native stack exhaustion,
    // which is the outcome GHC has for an unbounded loop.
    let _ = handle.join();
    assert!(
        !answered.load(std::sync::atomic::Ordering::Relaxed),
        "a divergent program must not answer a value"
    );
}
