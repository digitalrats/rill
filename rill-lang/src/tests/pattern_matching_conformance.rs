//! Haskell 2010 pattern-matching conformance (§3.13, §3.17, §4.4.3).
//!
//! Each test pins a normative rule from the Report against GHC 9.10.3:
//! equation order, lazy var/wild/irrefutable/newtype patterns, literal
//! patterns through `Eq`/`fromInteger`, as-patterns, list/record/negative/infix
//! patterns, pattern guards, `where` on alternatives, `do` pattern binds, lazy
//! pattern bindings and list comprehensions.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `decls` with `expr` as the probe and run it once in Complete mode.
fn eval_complete(decls: &str, expr: &str) -> Result<WorldState<f32, 256>, String> {
    eval_mode::<256>(decls, expr, ForeignRegistry::new(), Mode::Complete).map_err(|e| e.to_string())
}

fn as_float(world: &WorldState<f32, 256>, v: &crate::arena::Value32) -> f64 {
    match (un_double(world, v), un_int(world, v)) {
        (Some(f), _) => f,
        (None, Some(i)) => i as f64,
        _ => f64::from(
            integer_value(world, v)
                .to_string()
                .parse::<f64>()
                .unwrap_or(f64::NAN),
        ),
    }
}

fn assert_float(decls: &str, expr: &str, want: f64) {
    let world = eval_complete(decls, expr)
        .unwrap_or_else(|e| panic!("`{expr}` must compile and run: {e}\ndecls:\n{decls}"));
    let v = out_value(&world);
    let got = as_float(&world, &v);
    assert_eq!(got, want, "`{expr}` produced {v:?}");
}

fn assert_bool(decls: &str, expr: &str, want: bool) {
    let world = eval_complete(decls, expr)
        .unwrap_or_else(|e| panic!("`{expr}` must compile and run: {e}\ndecls:\n{decls}"));
    let v = out_value(&world);
    assert_eq!(v.as_bool(), Some(want), "`{expr}` produced {v:?}");
}

fn assert_float_list(decls: &str, expr: &str, want: &[f64]) {
    let mut world = eval_complete(decls, expr)
        .unwrap_or_else(|e| panic!("`{expr}` must compile and run: {e}\ndecls:\n{decls}"));
    let start = world.result().expect("the run produced a result");
    let refs = list_elems(&mut world, start);
    let got: Vec<f64> = refs
        .iter()
        .map(|r| {
            let v = world.arena().get(*r).expect("element resolves").clone();
            as_float(&world, &v)
        })
        .collect();
    assert_eq!(got, want, "`{expr}` produced the wrong list");
}

fn assert_faults(decls: &str, expr: &str) -> String {
    match eval_complete(decls, expr) {
        Ok(world) => {
            let v = out_value(&world);
            panic!("`{expr}` must fault, but produced {v:?}");
        }
        Err(e) => e,
    }
}

fn compile_err(decls: &str, expr: &str) -> String {
    match eval_complete(decls, expr) {
        Ok(_) => panic!("`{expr}` must be rejected"),
        Err(e) => e,
    }
}

// ---------------------------------------------------------------------------
// Order and laziness
// ---------------------------------------------------------------------------

#[test]
fn equations_keep_source_order_and_do_not_force_earlier_variables() {
    // §4.4.3.1: equations translate to one ordered case over the arguments.
    // The variable equation comes FIRST and wins for 0.0 without forcing.
    assert_float("f x = 1.0; f 0.0 = 2.0;", "f 0.0", 1.0);
    assert_float("f x = 1.0; f 0.0 = 2.0;", r#"f (error "boom")"#, 1.0);
    // A variable equation in the MIDDLE still matches before later equations.
    assert_float("f 0.0 = 1.0; f x = 2.0; f 1.0 = 3.0;", "f 1.0", 2.0);
}

#[test]
fn case_var_and_wild_do_not_force_the_scrutinee() {
    // §3.17.2: var and wildcard match without evaluating their scrutinee.
    assert_float("", r#"case (error "boom") of { x -> 1.0 }"#, 1.0);
    assert_float("", r#"case (error "boom") of { _ -> 1.0 }"#, 1.0);
}

#[test]
fn newtype_patterns_are_a_coercion_not_a_tag_test() {
    // §3.17.2: matching `N pat` against `N v` matches `pat` against `v`; it
    // adds no strictness of its own.
    assert_float(
        r#"newtype N = N Double;"#,
        r#"case (error "boom") of { N x -> 5.0 }"#,
        5.0,
    );
    assert_float(
        r#"newtype N = N (Maybe Double);"#,
        r#"case (N (Just 3.0)) of { N (Just x) -> x; _ -> 0.0 }"#,
        3.0,
    );
    // The inner refutable pattern still forces to WHNF.
    assert_faults(
        r#"newtype N = N (Maybe Double);"#,
        r#"case (error "boom") of { N (Just x) -> 1.0; _ -> 0.0 }"#,
    );
}

// ---------------------------------------------------------------------------
// Literal patterns: `(==)` at the pattern type + fromInteger/fromRational
// ---------------------------------------------------------------------------

#[test]
fn integer_literal_patterns_are_polymorphic_through_eq_and_from_integer() {
    let decls = "f :: (Eq a, Num a) => a -> Double; f 2 = 1.0; f _ = 0.0;";
    assert_float(decls, "f (2 :: Int)", 1.0);
    assert_float(decls, "f (2 :: Integer)", 1.0);
    assert_float(decls, "f (2.0 :: Double)", 1.0);
    assert_float(decls, "f (3 :: Int)", 0.0);
    assert_float(decls, "f (3.5 :: Double)", 0.0);
}

#[test]
fn integer_literal_pattern_requires_eq_in_the_signature() {
    // §3.17.2: an integer literal pattern needs Num and Eq on the scrutinee.
    let msg = compile_err("f :: Num a => a -> Int; f 2 = 1; f _ = 0;", "f (2 :: Int)");
    assert!(
        msg.contains("Eq"),
        "the missing Eq constraint must be reported, got: {msg}"
    );
}

#[test]
fn nested_literal_patterns_work_inside_constructors() {
    let decls = "f (Just 2.0) = 1.0; f _ = 0.0;";
    assert_float(decls, "f (Just 2.0)", 1.0);
    assert_float(decls, "f (Just 3.0)", 0.0);
    assert_float(decls, "f Nothing", 0.0);
    assert_float("", "case (Just 2.0) of { Just 2.0 -> 1.0; _ -> 0.0 }", 1.0);
}

#[test]
fn char_and_string_literal_patterns_match_through_eq() {
    let ch = "f 'a' = 1.0; f _ = 0.0;";
    assert_float(ch, "f 'a'", 1.0);
    assert_float(ch, "f 'b'", 0.0);
    let st = r#"f "ab" = 1.0; f _ = 0.0;"#;
    assert_float(st, r#"f "ab""#, 1.0);
    assert_float(st, r#"f "ac""#, 0.0);
    assert_float(st, r#"f "a""#, 0.0);
    assert_float(
        "",
        r#"case (Just "ab") of { Just "ab" -> 1.0; _ -> 0.0 }"#,
        1.0,
    );
}

#[test]
fn negative_literal_patterns_are_literals() {
    let decls = "f (-1) = 10.0; f 1 = 20.0; f _ = 30.0;";
    assert_float(decls, "f (-1)", 10.0);
    assert_float(decls, "f 1", 20.0);
    assert_float(decls, "f 0", 30.0);
    let frac = "g (-1.5) = 1.0; g _ = 0.0;";
    assert_float(frac, "g (-1.5)", 1.0);
    assert_float(frac, "g 1.5", 0.0);
    assert_float("", "case (-2) of { -2 -> 1.0; _ -> 0.0 }", 1.0);
}

// ---------------------------------------------------------------------------
// As-patterns and irrefutable patterns
// ---------------------------------------------------------------------------

#[test]
fn as_pattern_binds_the_whole_value() {
    // GHC 9.10.3: `dupHead [1,2]` is `[1,1,2]` (`x : all` where `all` is the
    // whole list), so `head (tail ...)` is `1`, not `2`.
    let decls = "dupHead [] = []; dupHead all@(x : _) = x : all;";
    assert_float(decls, "head (dupHead [1.0, 2.0])", 1.0);
    assert_float(decls, "head (tail (dupHead [1.0, 2.0]))", 1.0);
    // `x@y` where both are variables: both bind the same value.
    assert_float("f a@b = a + b;", "f 3.0", 6.0);
    // Nested as-patterns at several levels (the tuple's own pattern).
    let nested = "f pair@(xs@(x : _), ys) = x + head ys + head (fst pair);";
    assert_float(nested, "f ([1.0, 2.0], [3.0, 4.0])", 5.0);
    let _ = decls;
}

#[test]
fn as_pattern_nested_example() {
    let decls = "f (xs@(x : _), ys) = x + head ys;";
    assert_float(decls, "f ([1.0, 2.0], [3.0, 4.0])", 4.0);
    let decls = "f pair@(xs@(x : _), ys) = x + head ys + head (fst pair);";
    assert_float(decls, "f ([1.0, 2.0], [3.0, 4.0])", 5.0);
}

#[test]
fn as_pattern_strictness_is_the_inner_patterns() {
    // `all@(x:_)` forces like `(x:_)`.
    assert_faults(r#"f all@(x : _) = x; f [] = 0.0;"#, r#"f (error "boom")"#);
    // `all@(~(x:_))` is irrefutable like its inner pattern.
    assert_float(
        r#"f all@(~(x : _)) = 1.0; f [] = 0.0;"#,
        r#"f (error "boom")"#,
        1.0,
    );
    // Using x inside the irrefutable inner pattern forces the deferred match.
    assert_faults(
        r#"f all@(~(x : _)) = x; f [] = 0.0;"#,
        r#"f (error "boom")"#,
    );
}

#[test]
fn as_pattern_requires_no_whitespace_around_at() {
    for src in [
        "f xs @ (x : _) = x; f [] = 0.0;",
        "f (xs @ (x : _)) = x; f [] = 0.0;",
        "f (xs@ (x : _)) = x; f [] = 0.0;",
        "f (xs @(x : _)) = x; f [] = 0.0;",
    ] {
        let msg = compile_err(src, "f [1.0]");
        assert!(
            msg.contains("whitespace") || msg.contains("parse") || msg.contains("@"),
            "`{src}` must be rejected with an as-pattern diagnostic, got: {msg}"
        );
    }
}

#[test]
fn irrefutable_patterns_are_lazy_until_a_bound_variable_is_used() {
    assert_float("", r#"case (error "boom") of { ~(Just x) -> 1.0 }"#, 1.0);
    assert_float("", "case Nothing of { ~(Just x) -> 1.0 }", 1.0);
    assert_faults("", "case Nothing of { ~(Just x) -> x }");
    // `~pat` is a `pat`, not an `apat`: a λ parameter needs parentheses around
    // it (GHC 9.10.3 rejects `\(~(x, y) -> 5.0)` with a parse error).
    assert_float("", r#"(\( ~(x, y)) -> 5.0) (error "boom")"#, 5.0);
    assert_float(r#"f ~(x, y) = 5.0;"#, r#"f (error "boom")"#, 5.0);
    assert_float("", "case Just (1.0, 2.0) of { ~(Just (x, y)) -> x }", 1.0);
}

// ---------------------------------------------------------------------------
// List, record, infix and constructor patterns
// ---------------------------------------------------------------------------

#[test]
fn list_patterns_desugar_to_cons_chains() {
    let decls = "f [x, y] = x + y; f _ = 0.0;";
    assert_float(decls, "f [1.0, 2.0]", 3.0);
    assert_float(decls, "f [1.0]", 0.0);
    assert_float(decls, "f [1.0, 2.0, 3.0]", 0.0);
    let lit = "g [1.0, 2.0] = 1.0; g _ = 0.0;";
    assert_float(lit, "g [1.0, 2.0]", 1.0);
    assert_float(lit, "g [1.0, 3.0]", 0.0);
}

#[test]
fn record_patterns_match_fields_by_name() {
    let decls = "data R = R { ra :: Double, rb :: Double }; \
                 f R { ra = x } = x; f _ = 0.0;";
    assert_float(decls, "f (R { ra = 3.0, rb = 4.0 })", 3.0);
    assert_float(
        "data R = R { ra :: Double, rb :: Double }; g R {} = 7.0; g _ = 0.0;",
        "g (R { ra = 1.0, rb = 2.0 })",
        7.0,
    );
    assert_float(
        "data R = R { ra :: Double, rb :: Double }; \
         h R { rb = y, ra = x } = x + y; h _ = 0.0;",
        "h (R { ra = 3.0, rb = 4.0 })",
        7.0,
    );
    assert_float(
        "data R = R { ra :: Double }; data W = W R; \
         f (W R { ra = x }) = x; f _ = 0.0;",
        "f (W (R { ra = 5.0 }))",
        5.0,
    );
}

#[test]
fn record_pattern_errors_on_unknown_or_duplicate_fields() {
    let unknown = compile_err(
        "data R = R { ra :: Double }; f R { nope = x } = x; f _ = 0.0;",
        "f (R { ra = 1.0 })",
    );
    assert!(
        unknown.contains("nope") || unknown.contains("field"),
        "unknown record field must be rejected, got: {unknown}"
    );
    let dup = compile_err(
        "data R = R { ra :: Double }; f R { ra = x, ra = y } = x; f _ = 0.0;",
        "f (R { ra = 1.0 })",
    );
    assert!(
        dup.contains("ra") || dup.contains("field"),
        "duplicate record field must be rejected, got: {dup}"
    );
}

#[test]
fn record_patterns_test_fields_in_written_order() {
    // Fields are matched in the order named in the pattern (§3.17.2).
    let decls = "data R = R { ra :: Double, rb :: Double }; \
                 f R { rb = 2.0, ra = 1.0 } = 1.0; f _ = 0.0;";
    // `ra` is 1.0 and matches; `rb` is bottom and is tested second -> fault.
    assert_faults(decls, r#"f (R { ra = 1.0, rb = error "boom" })"#);
    let decls2 = "data R = R { ra :: Double, rb :: Double }; \
                  f R { ra = 1.0, rb = 2.0 } = 1.0; f _ = 0.0;";
    // `ra` is 0.0 so the first test fails before `rb` (bottom) is demanded.
    assert_float(decls2, r#"f (R { ra = 0.0, rb = error "boom" })"#, 0.0);
}

#[test]
fn user_defined_infix_constructor_patterns() {
    let decls = "data T = Double :*: Double; f (a :*: b) = a + b;";
    assert_float(decls, "f (1.0 :*: 2.0)", 3.0);
    let backtick = "data B = Double `Pair` Double; f (a `Pair` b) = a + b;";
    assert_float(backtick, "f (1.0 `Pair` 2.0)", 3.0);
}

// ---------------------------------------------------------------------------
// Linearity
// ---------------------------------------------------------------------------

#[test]
fn patterns_must_be_linear() {
    for (decls, expr) in [
        ("f (x, x) = x;", "f (1.0, 2.0)"),
        ("f x x = x;", "f 1.0 2.0"),
        ("f x@(x : _) = x; f _ = 0.0;", "f [1.0]"),
        ("probe = case (1.0, 2.0) of { (y, y) -> y };", ""),
        ("probe = \\(x, x) -> x;", ""),
    ] {
        let msg = compile_err(decls, expr);
        assert!(
            msg.contains("x")
                || msg.contains("y")
                || msg.contains("linear")
                || msg.contains("bound")
                || msg.contains("Conflicting"),
            "`{decls}` must fail the linearity rule, got: {msg}"
        );
    }
}

// ---------------------------------------------------------------------------
// Guards, where on alternatives
// ---------------------------------------------------------------------------

#[test]
fn pattern_guards_bind_and_fall_through() {
    let decls = "f x | Just y <- x, y > 0.0 = y | otherwise = 0.0;";
    assert_float(decls, "f (Just 3.0)", 3.0);
    assert_float(decls, "f (Just (0.0 - 1.0))", 0.0);
    assert_float(decls, "f Nothing", 0.0);
    let cased = "g x = case x of { v | Just y <- v, y > 0.0 -> y; _ -> 9.0 };";
    assert_float(cased, "g (Just 3.0)", 3.0);
    assert_float(cased, "g (Just (0.0 - 1.0))", 9.0);
    assert_float(cased, "g Nothing", 9.0);
}

#[test]
fn let_guards_and_guard_sequences() {
    let decls = "f x | let y = 5.0 = y | otherwise = 0.0;";
    assert_float(decls, "f 1.0", 5.0);
    let seq = "f x | x > 0.0, x < 10.0 = 1.0 | otherwise = 2.0;";
    assert_float(seq, "f 5.0", 1.0);
    assert_float(seq, "f 20.0", 2.0);
    let pat_let = "f x | Just y <- x, let z = y + 1.0, z > 2.0 = z | otherwise = 0.0;";
    assert_float(pat_let, "f (Just 3.0)", 4.0);
    let shadow = "f x | Just x <- x, x > 0.0 = x | otherwise = 0.0;";
    assert_float(shadow, "f (Just 2.0)", 2.0);
}

#[test]
fn where_on_case_alternatives_and_guarded_equations() {
    // GHC 9.10.3 requires the `where` block of a case alternative to be
    // braced (or layout-indented); `where z = 1.0` on one line is a parse
    // error there, so the valid braced form is what this pins.
    let alt = "f x = case x of { Just y -> y + z where { z = 1.0 }; Nothing -> 0.0 };";
    assert_float(alt, "f (Just 2.0)", 3.0);
    assert_float(alt, "f Nothing", 0.0);
    let eq = "g x | x > 0.0 = x + y | otherwise = 0.0 where y = 10.0;";
    assert_float(eq, "g 1.5", 11.5);
    assert_float(eq, "g (0.0 - 1.0)", 0.0);
    let cg = "h x = case x of { Just y | y > 0.0 -> y + z where { z = 1.0 }; _ -> 0.0 };";
    assert_float(cg, "h (Just 2.0)", 3.0);
    assert_float(cg, "h (Just 0.0)", 0.0);
}

// ---------------------------------------------------------------------------
// do pattern binds, pattern bindings, list comprehensions, undefined
// ---------------------------------------------------------------------------

#[test]
fn do_pattern_binds_translate_through_fail() {
    // GHC 9.10.3: a `do` pattern binds against the UNWRAPPED element of the
    // monadic action (`Just x <- Just (Just 3.0)`), so the inner value is the
    // `Maybe Double` here.
    let ok = "case (do { Just x <- Just (Just (3.0 :: Double)); return x }) of { Just v -> v; Nothing -> 0.0 }";
    assert_float("", ok, 3.0);
    let fail = "case (do { Just x <- (Nothing :: Maybe (Maybe Double)); return x }) of { Just v -> v; Nothing -> 9.0 }";
    assert_float("", fail, 9.0);
    let tup = "case (do { (a, b) <- Just ((1.0 :: Double), 2.0); return (a + b) }) of { Just v -> v; Nothing -> 0.0 }";
    assert_float("", tup, 3.0);
    let list = "do { Just x <- [Just (1.0 :: Double), Nothing, Just 2.0]; return x }";
    assert_float_list("", list, &[1.0, 2.0]);
}

#[test]
fn pattern_bindings_are_lazy_and_see_the_enclosing_scope() {
    assert_float("", "let (a, b) = (1.0, error \"boom\") in a", 1.0);
    assert_float("", "let (a, b) = (error \"boom\", 1.0) in b", 1.0);
    assert_float("", "let (a, b) = error \"boom\" in 5.0", 5.0);
    assert_float("f x = a + b where (a, b) = (x, 1.0);", "f 3.0", 4.0);
    assert_float("f x = let (a, b) = (x, 1.0) in a + b;", "f 3.0", 4.0);
    assert_float("(a, b) = (1.0, 2.0); probe = a + b;", "probe", 3.0);
    assert_float("", "let Just x = Just 3.0 in x", 3.0);
    assert_faults("", "let Just x = Nothing in x");
}

#[test]
fn list_comprehensions_translate_per_the_report() {
    assert_float_list("", "[x | x <- [1.0, 2.0, 3.0], x > 1.5]", &[2.0, 3.0]);
    assert_float_list(
        "",
        "[x + y | x <- [1.0, 2.0], y <- [10.0, 20.0]]",
        &[11.0, 21.0, 12.0, 22.0],
    );
    assert_float_list(
        "",
        "[x | Just x <- [Just 1.0, Nothing, Just 2.0]]",
        &[1.0, 2.0],
    );
    assert_float_list("", "[y | x <- [1.0, 2.0], let y = x + 1.0]", &[2.0, 3.0]);
}

#[test]
fn undefined_is_the_prelude_bottom() {
    assert_float("", "case undefined of { x -> 1.0 }", 1.0);
    assert_faults("", "(undefined :: Double)");
}

#[test]
fn guarded_match_fallthrough_keeps_arm_order() {
    // First matching equation guard wins; a failed guard falls to the next
    // alternative of the same pattern before the next equation.
    let decls = "g (Just x) | x > 0.0 = 1.0; g (Just x) = 2.0; g Nothing = 3.0;";
    assert_float(decls, "g (Just 2.0)", 1.0);
    assert_float(decls, "g (Just (0.0 - 2.0))", 2.0);
    assert_float(decls, "g Nothing", 3.0);
    assert_bool("", "True", true);
}
