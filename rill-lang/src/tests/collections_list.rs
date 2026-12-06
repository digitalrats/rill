//! End-to-end list-collection tests: literals, cons/head/tail/length/map/foldl/filter.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value;
use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `src` against an empty foreign registry and RUN it once (the
/// single-run value surface), returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_importing_with(&["Data.Array"], decls, expr, ffi).unwrap()
}

#[test]
fn list_literal_length_and_head() {
    let prog = run("probe = length [1.0, 2.0, 3.0];");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_int(&prog, &value, 3);
}

#[test]
fn cons_builds_list_and_head_is_maybe() {
    let prog = run(r"probe = case (head (cons 1.0 [])) of { Nothing -> 0.0; Just x -> x; };");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 1.0);
}

#[test]
fn map_fold_filter_over_list() {
    let prog = run(r"probe = foldl (\a -> \b -> a + b) 0.0 (map (\x -> x * 2.0) [1.0, 2.0, 3.0]);");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 12.0);
}

#[test]
fn list_grows_past_literal_capacity() {
    // Open collections: a `cons` past the former strict capacity is no longer
    // a runtime error — the list grows.
    let prog = run("xs = [1.0, 2.0]; probe = length (cons 3.0 (cons 4.0 xs));");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_int(&prog, &value, 4);
}

#[test]
fn cons_list_fold_sum() {
    // End-to-end: `list` gives an empty List; cons builds
    // 9 : 1 : [] and `foldl (+)` reduces it to 10.0.
    let prog = run(r"probe = foldl (\a -> \b -> a + b) 0.0 (cons 9.0 (cons 1.0 []));");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 10.0);
}

#[test]
fn cons_prepends_new_head() {
    // `cons x xs = x : xs` — the new element becomes the head. `head` of
    // `cons 9.0 (cons 1.0 (list))` must be `Just 9.0`; append semantics would
    // leave the old head 1.0 first.
    let prog = run("probe = head (cons 9.0 (cons 1.0 []));");
    let v = prog.result().unwrap();
    // `Just` is tag 1: §6.1.8 declares `data Maybe a = Nothing | Just a`, and
    // the tag is the declaration index (§4.2.1).
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Sum(1, payload) => {
            assert_double(&prog, &prog.arena().get(payload[0]).unwrap(), 9.0);
        }
        other => panic!("expected Just 9.0, got {other:?}"),
    }
}

#[test]
fn colon_is_cons_for_list_operands() {
    // `x : xs` — Haskell-style cons via the `:` overload. `:` is right-
    // associative for a List rhs: `1.0 : 2.0 : list` ≡ `1.0 : (2.0 : list)`.
    let prog = run("probe = length (1.0 : 2.0 : []);");
    let v = prog.result().unwrap();
    // `length` is `I# n#` — a LIFTED `Int`, so read the payload through the
    // value, not the word.
    assert_eq!(
        common::integral(&prog, prog.arena().get(v).unwrap()),
        2,
        "1.0 : 2.0 : [] must build a 2-element []"
    );
}

#[test]
fn colon_cons_chains_right_associatively() {
    // The parser builds `:` LEFT-associatively; a List-terminated chain is
    // re-associated right: `1.0 : 2.0 : 3.0 : list` ≡ 1.0 : (2.0 : (3.0 :
    // list)). Head must be the first element.
    let prog = run("probe = head (1.0 : 2.0 : 3.0 : []);");
    let v = prog.result().unwrap();
    // `Just` is tag 1 (§6.1.8 declaration order).
    match prog.arena().get(v).unwrap() {
        crate::arena::Value::Sum(1, payload) => {
            assert_eq!(
                un_double(&prog, prog.arena().get(payload[0]).unwrap()),
                Some(1.0),
                "head of a cons chain must be the first element"
            );
        }
        other => panic!("expected Just 1.0, got {other:?}"),
    }
}

#[test]
fn colon_seq_still_composes_buffers() {
    // `:` on Buffer operands stays Faust sequencing: a partial arrow
    // `onepole 200.0 0.7` applied to a constant +1.0 buffer (a zero-frequency
    // square wave).
    use crate::register;

    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_filters(&mut ffi);
    register::register_foreign_generators(&mut ffi);
    let (decls, expr) = "probe = onepole 200.0 (square 0.0 1.0 0.0);"
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_importing_with(&["Data.Array"], decls, expr, ffi).unwrap();
    let mut out = [0.0f32; 64];
    let r = prog.result().unwrap();
    assert!(prog.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| v.is_finite()),
        "onepole seq output must be finite"
    );
    assert!(
        out[0] > 0.0,
        "onepole must pass a DC step, got out[0]={}",
        out[0]
    );
}

#[test]
fn fold_rejects_wrong_arity_closure_at_compile_time() {
    // `foldl` calls its closure with (acc, elem), so a unary closure is a type
    // error. It used to compile and then panic the runtime path with an
    // index-out-of-bounds in `call_closure_args`.
    let err = match compile_eval::<f32, 256>(
        r"probe = foldl (\a -> a) 0.0 [1.0, 2.0, 3.0];",
        "probe",
        Mode::Realtime,
    ) {
        Ok(_) => panic!("wrong-arity fold closure must not compile"),
        Err(e) => e,
    };
    // The MESSAGE is not pinned to a phrase neither compiler produces: GHC
    // 9.10.3 says "Couldn't match expected type 'a0 -> a1' with actual type
    // 'a1'", and rill reports the same failure as a self-referential type.
    // What matters — and what this test exists for — is that a unary closure
    // is REJECTED at compile time instead of panicking the runtime path.
    let text = format!("{err:?}");
    assert!(
        text.contains("recursive function type") || text.contains("binary function"),
        "the unary closure must be rejected at compile time, got {err:?}"
    );
}

#[test]
fn a_binary_lambda_is_a_unary_function_returning_a_function() {
    // Haskell 2010 §3.3: `\a -> \b -> b` and `\a b -> b` are the SAME value,
    // and it IS a unary function — of result type `t -> t`. So `map` accepts it
    // and the result is a list of FUNCTIONS.
    //
    // MEASURED on GHC 9.10.3 (-XHaskell2010):
    //
    //     map (\a b -> b) :: [a] -> [t -> t]
    //
    // This test used to assert the OPPOSITE — that `map (\a -> \b -> b)` must
    // not compile, with a "unary function" message. That was a rule the
    // language does not have: the interpreter calls the closure one argument at
    // a time (`call_closure_single`), so a binary closure simply returns a
    // function, exactly as its type says. Pinning the refusal made a legal
    // program uncompilable.
    //
    // The two spellings must produce the SAME value, so both are measured here
    // and compared: §3.3 says the arity is sugar, and sugar that changes a
    // result would not be sugar.
    let shapes: Vec<Option<&'static str>> = [
        r"probe = map (\a -> \b -> b) [1.0, 2.0];",
        r"probe = map (\a b -> b) [1.0, 2.0];",
    ]
    .iter()
    .map(|src| {
        let prog = run(src);
        let v = prog.result().expect("`map` returns a list");
        match prog.arena().get(v) {
            // A list is a chain of `Cons` ending in `Nil`; its elements are
            // values, and a function element is a `Callable`.
            Some(Value::Cons(head, _)) => match prog.arena().get(*head) {
                Some(Value::Callable { .. }) => Some("function"),
                Some(_) => None,
                None => Some("dangling"),
            },
            _ => None,
        }
    })
    .collect();
    assert_eq!(
        shapes,
        vec![Some("function"), Some("function")],
        "both spellings of an n-ary lambda must hold functions, and must agree"
    );
}

#[test]
fn list_empty_has_zero_length() {
    // `list` (no capacity arg) is an empty list with length 0.
    let prog = run("probe = length [];");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_int(&prog, &value, 0);
}

#[test]
fn map_result_element_type_comes_from_the_whole_expression() {
    // A map whose closure RETURNS a Double is typed `List Double`, so a later
    // `cons 4.0` typechecks.
    //
    // The element type is decided by the WHOLE expression, not by the source
    // literal alone: `[1, 2, 3]` is a literal with no annotation, so its
    // element type is free and the closure's `Fractional` demand fixes it to
    // `Double`. MEASURED on GHC 9.10.3 with -XHaskell2010 as the ONLY flag
    // (`-ddump-types`): `r = cons' 4.0 (map (\x -> x + 0.5) [1, 2, 3])` infers
    // `r :: [Double]` and COMPILES. rill agrees: the same expression infers
    // `List Double` and compiles.
    //
    // `Fractional Int` appears only when `Int` is imposed from OUTSIDE, by a
    // signature or an annotation — which the second half pins:
    // `map (\x -> x + 0.5) ([1,2,3] :: [Int])` → "No instance for 'Fractional
    // Int' arising from the literal '0.5'" (GHC, same flag).
    assert!(
        compile_eval::<f32, 256>(
            r"probe = cons 4.0 (map (\x -> if x > 0 then 1.0 else 0.0) [1, 2, 3]);",
            "probe",
            Mode::Realtime,
        )
        .is_ok(),
        "a type-changing map followed by a Double cons must compile"
    );
    // An UNANNOTATED literal takes the type its context demands, so this
    // program is `List Double` in both implementations and compiles.
    assert!(
        compile_eval::<f32, 256>(
            r"probe = cons 4.0 (map (\x -> x + 0.5) [1, 2, 3]);",
            "probe",
            Mode::Realtime,
        )
        .is_ok(),
        "an unannotated [] literal is fixed by the closure's Fractional \
         demand: GHC infers `[Double]` and compiles"
    );
    // The ANNOTATED form is the one that must be rejected: `Int` is imposed,
    // and `0.5` has no `Fractional Int` instance.
    assert!(
        compile_eval::<f32, 256>(
            r"probe = cons 4.0 (map (\x -> x + 0.5) ([1, 2, 3] :: [Int]));",
            "probe",
            Mode::Realtime,
        )
        .is_err(),
        "`x + 0.5` over an ANNOTATED `[Int]` element is `Fractional Int` \
         (GHC: No instance for 'Fractional Int')"
    );
    // End-to-end length 4: the source needs spare capacity for the cons (map
    // preserves the source cap).
    let prog = run(
        r"probe = length (cons 4.0 (map (\x -> x + 0.5) (cons 3.0 (cons 2.0 (cons 1.0 [])))));",
    );
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_int(&prog, &value, 4);
}

#[test]
fn map_preserves_type_when_closure_returns_same_type() {
    // A same-type closure (`x * 2.0` : Double -> Double) keeps the map result a
    // `List Double` — the common case must keep typechecking.
    let prog = run(r"probe = length (map (\x -> x * 2.0) [1.0, 2.0, 3.0]);");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_int(&prog, &value, 3);
}

#[test]
fn match_over_non_analyzable_scrutinee_dispatches_at_runtime() {
    // `head (filter ...)` is not statically analyzable — the runtime dispatch
    // must select `Just` and expose its payload (regression for the old
    // static-only behavior which rejected it).
    let prog = run(
        r"probe = case (head (filter (\x -> x > 1.0) [1.0, 2.0, 3.0])) of { Nothing -> 0.0; Just x -> x; };",
    );
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 2.0);
}
