//! Haskell 2010 surface-syntax gaps that the lexer/parser must fill before the
//! language can claim conformance. Each test asserts a COMPUTED value (or the
//! exact diagnostic), never merely that compilation succeeds.
//!
//! Task 2 covers the lexical layer:
//!
//! * backtick infix application (§3.4) — ``a `f` b`` ≡ `f a b`
//! * `++` list append (Prelude, `infixr 5`)
//! * nested block comments (§2.2) — `{- … {- … -} … -}`
//! * `{-# … #-}` pragmas must keep lexing as pragmas, not as block comments
//!
//! Later tasks in this file extend the suite (guards/sections/`where`, `let`
//! bindings of function values, list comprehensions); the module is organised
//! one `mod` per task group so those additions do not disturb the assertions
//! below.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::error::CompileError;
use common::*;

/// Compile `decls` + the value expression `expr`, run it once, and return the
/// run's result value.
fn value_of(decls: &str, expr: &str) -> Value {
    let world = eval(decls, expr).expect("the source must compile and run");
    out_value(&world)
}

/// The compile error for a source that must be rejected.
fn error_of(decls: &str, expr: &str) -> CompileError {
    match eval(decls, expr) {
        Ok(_) => panic!("expected a compile error for `{expr}`"),
        Err(e) => e,
    }
}

/// The `Double` payloads of the `List` that `decls` + `expr` evaluates to.
///
/// Order-sensitive: the `++` fixity tests assert ELEMENT ORDER, because
/// `length`/sum are invariant under regrouping and would pass under both the
/// correct and the incorrect reading.
fn list_of(decls: &str, expr: &str) -> Vec<f64> {
    let mut world = eval(decls, expr).expect("the source must compile and run");
    let start = world.result().expect("the program produced no result");
    list_elems(&mut world, start)
        .iter()
        .map(|r| {
            let v = world.arena().get(*r).expect("element resolves");
            un_double(&world, v).unwrap_or_else(|| panic!("expected a Double element, got {v:?}"))
        })
        .collect()
}

/// The `Double` payload of the value expression.
fn float_of(decls: &str, expr: &str) -> f64 {
    let world = eval(decls, expr).expect("the source must compile and run");
    let v = out_value(&world);
    un_double(&world, &v).unwrap_or_else(|| panic!("expected a Double result, got {v:?}"))
}

/// Assert `decls` + `expr` evaluates to the LIFTED `Int` `want`.
///
/// `data Int = I# Int#`, so a typed `Int` result is `Sum(I#, [Int#])` — GHC's
/// `unI#` is the single projection that reads it.
fn assert_int(decls: &str, expr: &str, want: i64) {
    let world = eval(decls, expr).expect("the source must compile and run");
    let v = out_value(&world);
    match un_int(&world, &v) {
        Some(got) => assert_eq!(got, want, "`{expr}` produced {v:?}"),
        None => panic!("expected an Int result for `{expr}`, got {v:?}"),
    }
}

/// Assert `decls` + `expr` evaluates to the LIFTED `Double` `want`.
///
/// `data Double = D# Double#`, so a typed result is `Sum(D#, [Double#])`: the
/// number is one projection down, never a bare `DoubleHash`.
fn assert_float(decls: &str, expr: &str, want: f64) {
    let world = eval(decls, expr).expect("the source must compile and run");
    let v = out_value(&world);
    match un_double(&world, &v) {
        Some(got) => assert_eq!(got, want, "`{expr}` produced {v:?}"),
        None => panic!("expected a Double result for `{expr}`, got {v:?}"),
    }
}

/// The boolean a `Bool` constructor value denotes (`False` → tag 0,
/// `True` → tag 1 — `data Bool = False | True`).
fn bool_of(decls: &str, expr: &str) -> bool {
    let v = value_of(decls, expr);
    v.as_bool()
        .unwrap_or_else(|| panic!("expected a Bool result, got {v:?}"))
}

/// Haskell 2010 §3.4 — backtick infix application.
mod backticks {
    use super::*;

    #[test]
    fn backtick_infix_application() {
        // `` 1.0 `add` 2.0 `` desugars to `add 1.0 2.0`.
        assert_float("add a b = a + b;", "1.0 `add` 2.0", 3.0);
    }

    #[test]
    fn backtick_binds_tighter_than_arithmetic() {
        // A backticked function has default fixity `infixl 9`, so it binds
        // tighter than every builtin operator including `*` (`infixl 7`):
        // `2.0 * 1.0 `add` 2.0` ≡ `2.0 * (add 1.0 2.0)` = 6.0.
        assert_float("add a b = a + b;", "2.0 * 1.0 `add` 2.0", 6.0);
        // ... while juxtaposed application still binds tighter than a backtick:
        // `1.0 `add` neg 2.0` ≡ `add 1.0 (neg 2.0)` = -1.0.
        assert_float(
            "add a b = a + b; neg x = 0.0 - x;",
            "1.0 `add` neg 2.0",
            -1.0,
        );
    }

    #[test]
    fn backtick_requires_two_backticks() {
        // An opening backtick with no closing one is a parse error, not a panic.
        let err = error_of("add a b = a + b;", "1.0 `add 2.0");
        assert!(
            matches!(err, CompileError::Parse { .. }),
            "expected a parse error, got {err}"
        );
    }
}

/// `++` — list append (`infixr 5` in Haskell 2010 §4.4.2), a first-class
/// Prelude function `(++) :: [a] -> [a] -> [a]`.
///
/// Every assertion below is ORDER-sensitive: element order (or a numeric value
/// that differs between groupings), never `length` or a sum. Regrouping a
/// concatenation cannot change its length, so a length assertion would pass
/// under both the correct and the incorrect reading and prove nothing.
mod list_append {
    use super::*;

    #[test]
    fn list_append_operator() {
        // Element order, not just the count.
        assert_eq!(list_of("", "[1.0, 2.0] ++ [3.0]"), vec![1.0, 2.0, 3.0]);
        assert_eq!(list_of("", "[] ++ [7.0]"), vec![7.0]);
        assert_eq!(list_of("", "[7.0] ++ []"), vec![7.0]);
    }

    #[test]
    /// A `where` that OPENS A BLOCK is a keyword even when the next definition
    /// begins with `(`.
    ///
    /// MEASURED DEFECT (fixed): the lexer's `followed_by_paren` call-guard
    /// looked PAST whitespace — INCLUDING NEWLINES — so
    /// `module M (entry) where` followed by a `(++)` definition demoted `where`
    /// to an identifier and the header became `expected KwWhere, found
    /// Ident("where")`. GHC 9.10.3 measures that `where` has no term-level
    /// spelling at all (`where x = x` → `parse error on input 'where'`,
    /// `f = (where) 1.0` → same), so there was no call form to protect.
    #[test]
    fn a_where_before_a_parenthesised_definition_is_still_a_keyword() {
        // `1.0 * 10.0 + 2.0`, i.e. the user `++` applied ONCE — the point is
        // that the definition PARSED, so the value is whatever that operator
        // computes.
        // A user `++` needs the §5.6.2 escape hatch (GHC: `Ambiguous occurrence`).
        assert_float(
            "module M (mk) where\nimport Prelude hiding ((++));\n(++) a b = a * 10.0 + b;\nmk = 1.0 ++ 2.0;",
            "mk",
            12.0,
        );
    }

    #[test]
    fn list_append_is_right_associative_at_value_level() {
        // `infixr 5` associativity is only observable through an operator whose
        // two groupings differ. List concatenation is associative, so the
        // Prelude `++` cannot show it; a USER `++` packs `a` and `b` as
        // `a * 10 + b`:
        //   right: 1 * 10 + (2 * 10 + 3) = 33
        //   left:  (1 * 10 + 2) * 10 + 3 = 123
        //
        // A user `++` beside the Prelude's is `Ambiguous occurrence` in GHC
        // 9.10.3 (measured), so §5.6.2's `hiding` is what makes it legal.
        let decls = "import Prelude hiding ((++)); (++) a b = a * 10.0 + b;";
        assert_eq!(float_of(decls, "1.0 ++ 2.0 ++ 3.0"), 33.0);
        // The parenthesized spellings pin what the numbers mean.
        assert_eq!(float_of(decls, "(1.0 ++ 2.0) ++ 3.0"), 123.0);
        assert_eq!(float_of(decls, "1.0 ++ (2.0 ++ 3.0)"), 33.0);
    }

    #[test]
    fn cons_and_append_share_level_five() {
        // §4.4.2: `:` and `++` are BOTH `infixr 5`, so they mix without
        // parentheses and nest to the right:
        //   `[1.0] ++ 2.0 : [3.0]` ≡ `[1.0] ++ (2.0 : [3.0])` = [1,2,3]
        // The WRONG grouping, `([1.0] ++ 2.0) : [3.0]`, does not even type:
        // it conses a List onto a List, where `:` wants one element and a list.
        assert_eq!(list_of("", "[1.0] ++ 2.0 : [3.0]"), vec![1.0, 2.0, 3.0]);
        assert_eq!(
            list_of("", "[1.0] ++ (2.0 : [3.0])"),
            vec![1.0, 2.0, 3.0],
            "the parenthesized form must agree with the inferred grouping"
        );
        assert!(
            eval("", "([1.0] ++ 2.0) : [3.0]").is_err(),
            "the WRONG grouping must not type — otherwise this test cannot \
             distinguish the two readings"
        );

        // The mirror direction: `1.0 : [2.0] ++ [3.0]` ≡ `1.0 : ([2.0] ++ [3.0])`.
        assert_eq!(list_of("", "1.0 : [2.0] ++ [3.0]"), vec![1.0, 2.0, 3.0]);
        assert_eq!(list_of("", "1.0 : ([2.0] ++ [3.0])"), vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn append_binds_tighter_than_comparison() {
        // `++` (5) binds tighter than `==` (4), so the comparison sees the
        // CONCATENATED list. Order-sensitive: the right-hand list is a literal
        // equal to the concatenation only in the correct grouping.
        assert!(bool_of("", "[1.0] ++ [2.0] == [1.0, 2.0]"));
        assert!(!bool_of("", "[1.0] ++ [2.0] == [2.0, 1.0]"));
    }

    #[test]
    fn append_is_usable_as_a_first_class_function() {
        // Haskell 2010 Prelude: `(++) :: [a] -> [a] -> [a]` is an ordinary
        // function value, not only infix sugar.
        assert_eq!(list_of("", "(++) [1.0] [2.0, 3.0]"), vec![1.0, 2.0, 3.0]);
        assert_eq!(
            list_of("app = (++);", "app [1.0, 2.0] [3.0]"),
            vec![1.0, 2.0, 3.0]
        );
    }
}

/// Haskell 2010 §4.4.2 fixity: the logic operators and non-associativity.
///
/// `true || false && false` is the canonical discriminator: with `&&` at level
/// 3 and `||` at level 2 it is `True`; with BOTH at the same level (the bug this
/// table had) it is `False`, because `false && false` is grouped away.
mod fixity_4_4_2 {
    use super::*;

    #[test]
    fn and_binds_tighter_than_or() {
        // `infixr 2 ||`, `infixr 3 &&`: `true || (false && false)` = True.
        assert!(bool_of("", "true || false && false"));
        // The mirror: with `||` tighter this would be `(true || false) && false`
        // = False. Both spellings therefore pin the ORDER, not just the value
        // `False` that the old flat table produced.
        assert!(!bool_of("", "(true || false) && false"));
        assert!(bool_of("", "true || (false && false)"));
    }

    #[test]
    fn logic_operators_are_right_associative() {
        // `infixr` on both. Associativity of `&&`/`||` is only observable under
        // a NON-associative operand, so the SHAPE is pinned at the parser level
        // (see `logic_operators_are_right_associative_and_ordered`). The
        // computed values below confirm the two spellings agree, which is the
        // value-level half of the contract.
        assert!(!bool_of("", "true && false && true"));
        assert_eq!(
            bool_of("", "true && false && true"),
            bool_of("", "true && (false && true)")
        );
        assert_eq!(
            bool_of("", "false || true || false"),
            bool_of("", "false || (true || false)")
        );
    }

    #[test]
    fn comparison_operators_are_non_associative() {
        // `infix 4`: `a == b == c` is a precedence error, not a left fold.
        // Checked as a parse error through the compile path, with the exact
        // diagnostic shape.
        for src in ["1.0 == 2.0 == 3.0", "1.0 < 2.0 <= 3.0", "a != b == c"] {
            let err = error_of("", src);
            assert!(
                matches!(err, CompileError::Parse { .. }),
                "`{src}` must be a parse error, got {err}"
            );
            assert!(
                err.to_string().contains("non-associative"),
                "`{src}`: the diagnostic must name the rule, got {err}"
            );
        }
        // Parenthesizing restores an `infix 4` chain — proving the error is
        // about associativity, not about the comparison operators themselves.
        // `(1.0 == 2.0) == (3.0 > 4.0)` is `False == False` = True, and
        // `(1.0 == 2.0) == (1.0 < 2.0)` is `False == True` = False, so a
        // re-grouped reading changes the value. (This half was previously
        // written around a user `sameB` helper because `Eq Bool` did not work;
        // `Bool` is an ordinary sum type whose derived `Eq` compares by
        // constructor tag, so the direct spelling is correct Haskell 2010.)
        assert!(bool_of("", "(1.0 == 2.0) == (3.0 > 4.0)"));
        assert!(!bool_of("", "(1.0 == 2.0) == (1.0 < 2.0)"));
        assert!(bool_of("", "1.0 < 2.0 && 2.0 < 3.0"));
    }

    #[test]
    fn comparison_binds_looser_than_arithmetic() {
        // `infix 4` vs `infixl 6`/`infixl 7`: `1.0 + 2.0 * 3.0 < 8.0` ≡
        // `(1.0 + (2.0 * 3.0)) < 8.0` = True. With the operands chosen so a
        // mis-grouping changes the RESULT: `1.0 + 2.0 * 3.0` is 7.0, but
        // `(1.0 + 2.0) * 3.0` would be 9.0 and the comparison False.
        assert!(bool_of("", "1.0 + 2.0 * 3.0 < 8.0"));
        assert!(!bool_of("", "(1.0 + 2.0) * 3.0 < 8.0"));
        assert_eq!(float_of("", "1.0 + 2.0 * 3.0"), 7.0);
    }

    #[test]
    fn subtraction_is_left_associative() {
        // `infixl 6`: `10.0 - 3.0 - 2.0` ≡ `(10.0 - 3.0) - 2.0` = 5.0.
        // Right-associative would be `10.0 - (3.0 - 2.0)` = 9.0.
        assert_eq!(float_of("", "10.0 - 3.0 - 2.0"), 5.0);
        assert_eq!(float_of("", "(10.0 - 3.0) - 2.0"), 5.0);
        assert_eq!(float_of("", "10.0 - (3.0 - 2.0)"), 9.0);
    }

    #[test]
    fn division_is_left_associative_and_tighter_than_addition() {
        // `infixl 7 /` over `infixl 6 +`: `2.0 + 8.0 / 4.0` = 4.0, and
        // `8.0 / 4.0 / 2.0` = `(8.0 / 4.0) / 2.0` = 1.0 (right would be 4.0).
        assert_eq!(float_of("", "2.0 + 8.0 / 4.0"), 4.0);
        assert_eq!(float_of("", "8.0 / 4.0 / 2.0"), 1.0);
    }
}

/// Haskell 2010 §2.2 — nested block comments.
mod block_comments {
    use super::*;

    #[test]
    fn nested_block_comment_is_skipped() {
        // Three levels of nesting, straddling a definition boundary.
        let decls = "{- outer {- middle {- deepest -} -} still outer -}\nx = 1.0;";
        assert_float(decls, "x + 2.0", 3.0);

        // The same inside an expression, with code on both sides.
        assert_float("", "1.0 {- a {- b -} c -} + 2.0", 3.0);
    }

    #[test]
    fn block_comment_may_span_lines() {
        // A multi-line comment is whitespace: the definitions before and after
        // it stay separate top-level definitions (layout must not fuse them).
        let decls = "x = 1.0;\n{- a comment\n   spanning {- two -}\n   lines -}\ny = 2.0;";
        assert_float(decls, "x + y", 3.0);
    }

    #[test]
    fn unterminated_block_comment_is_a_clean_lex_error() {
        // An unbalanced `{-` must be reported, never panic or silently run.
        let err = error_of("{- outer {- inner -}", "1.0");
        match err {
            CompileError::Lex { ref msg, .. } => {
                assert!(
                    msg.contains("unterminated block comment"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected a lex error, got {other}"),
        }
    }
}

/// `{-# … #-}` pragmas keep their meaning: pragma detection runs BEFORE block
/// comment handling.
mod pragmas {
    use super::*;

    #[test]
    fn mode_pragma_still_works() {
        // `MODE complete` flips the program into lazy mode, where user
        // recursion is legal: `sum_to 2.0` = 3.0. If the pragma were swallowed
        // as a `{- … -}` comment the program would stay in Strict mode and be
        // rejected as recursive — so the computed value proves both the lexing
        // and the effect of the pragma. (Depth is kept at 2: the value arena
        // caps deeper recursion independently of this change.)
        let decls = "{-# MODE complete #-}\n\
                    sum_to n = if n == 0.0 then 0.0 else n + sum_to (n - 1.0);";
        assert_float(decls, "sum_to 2.0", 3.0);
    }

    #[test]
    fn mode_pragma_is_not_a_comment_even_after_a_comment() {
        // A block comment first, then the pragma: the pragma must still be
        // recognised as the program's mode directive.
        let decls = "{- a leading comment -}\n\
                    {-# MODE complete #-}\n\
                    sum_to n = if n == 0.0 then 0.0 else n + sum_to (n - 1.0);";
        assert_float(decls, "sum_to 2.0", 3.0);
    }

    #[test]
    fn strict_pragma_still_rejects_recursion() {
        // The mirror image: `MODE realtime` must keep Strict semantics, i.e. the
        // pragma is interpreted (not ignored as a comment) in both directions.
        let decls = "{-# MODE realtime #-}\n\
                    sum_to n = if n == 0.0 then 0.0 else n + sum_to (n - 1.0);";
        let err = error_of(decls, "sum_to 3.0");
        assert!(
            err.to_string().contains("recursive"),
            "expected a recursion diagnostic, got {err}"
        );
    }
}

/// Haskell 2010 §4.4.3.3 — a `where` clause sees the declaration's own formal
/// parameters.
///
/// The clause is desugared to a `let` INSIDE the definition body (`desugar.rs`),
/// so the bindings resolve in the enclosing λ-environment. `f x = g where …`
/// must therefore read `x`; a `where` written around an explicit lambda
/// (`f = \x -> …`) must NOT — those are different scopes in Haskell 2010.
mod where_clause_scope {
    use super::*;

    #[test]
    fn where_sees_the_declaration_parameters() {
        // `g` closes over `x`; `f 1.0` = 1.0 + 1.0.
        assert_float("f x = g where { g = x + 1.0; };", "f 1.0", 2.0);
        // A parameterised `where` binding closes over it too.
        assert_float("f x = g 1.0 where { g y = y + x; };", "f 1.0", 2.0);
        // Two parameters, one of them used only inside the `where` clause.
        assert_float("f x z = g z where { g y = y + x; };", "f 1.0 2.0", 3.0);
    }

    #[test]
    fn where_bindings_are_visible_in_the_body() {
        assert_float(
            "f x = g 10.0 where { g y = y * h; h = x + 1.0; };",
            "f 1.0",
            20.0,
        );
    }

    #[test]
    fn where_captures_only_the_enclosing_lambda_parameters() {
        // `where` around the CURRIED nest (`f x y = … where …`) sees both
        // parameters.
        assert_float("f x y = g where { g = x * 10.0 + y; };", "f 2.0 3.0", 23.0);
        // `where` written around an EXPLICIT lambda captures nothing from it:
        // `f = \x -> e where { g = … }` leaves `x` out of the `where`'s scope,
        // so the `where` body sees only globals. The value proves the `x`
        // inside the `where` is the GLOBAL `x` (= 100.0), not the λ-parameter.
        assert_float(
            "x = 100.0; f = \\y -> z + y where { z = x + 1.0; };",
            "f 1.0",
            102.0,
        );
    }

    #[test]
    fn where_inside_a_let_block_sees_the_let_bound_names() {
        // A `where` binding whose own right-hand side is a `let` expression,
        // over names bound in that `let`.
        assert_float(
            "f x = g where { g = let { a = x + 1.0; } in a * 2.0; };",
            "f 1.0",
            4.0,
        );
    }
}

/// Haskell 2010 §4.4.3.1 — guards on a function definition.
///
/// Every alternative is a `(guard, body)` pair, desugared into a `case` arm's
/// `guards`; `otherwise` is the ordinary Prelude constant `otherwise = True`.
mod function_guards {
    use super::*;

    #[test]
    fn function_guards_with_otherwise() {
        let decls = "f x | x > 0.0 = 1.0 | otherwise = 2.0;";
        // Both sides of the guard, so the test distinguishes a working guard
        // from one that always takes the first alternative.
        assert_float(decls, "f 1.0", 1.0);
        assert_float(decls, "f (0.0 - 1.0)", 2.0);
    }

    #[test]
    fn guards_are_tried_in_source_order() {
        // `x > 1.0` is checked first: 2.0 takes the first body, 0.5 the second.
        let decls = "f x | x > 2.0 = 10.0 | x > 1.0 = 20.0 | otherwise = 30.0;";
        assert_float(decls, "f 3.0", 10.0);
        assert_float(decls, "f 1.5", 20.0);
        assert_float(decls, "f 0.0", 30.0);
    }

    #[test]
    fn guard_bodies_may_reference_the_parameters() {
        assert_float(
            "f x | x > 0.0 = x * 2.0 | otherwise = 0.0 - x;",
            "f 3.0",
            6.0,
        );
    }

    #[test]
    fn guarded_function_without_fallback_is_rejected() {
        // No `otherwise` and no `case`, so nothing covers the negative input:
        // the definition is non-exhaustive and must be a compile error rather
        // than a silent fall-through.
        let err = error_of("f x | x > 0.0 = 1.0;", "f 0.0");
        assert!(
            err.to_string().contains("non-exhaustive"),
            "expected a non-exhaustive diagnostic, got {err}"
        );
    }

    #[test]
    fn a_literal_true_guard_counts_as_the_fallback() {
        // `otherwise` has no special status in the rule: a literal `true`
        // covers the definition just as well.
        assert_float("f x | x > 0.0 = 1.0 | true = 2.0;", "f (0.0 - 1.0)", 2.0);
    }

    #[test]
    fn a_guard_that_is_not_a_bool_is_a_type_error() {
        let err = error_of("f x | x + 1.0 = 1.0 | otherwise = 2.0;", "f 1.0");
        assert!(
            err.to_string().contains("guard must be a Bool"),
            "expected a guard type diagnostic, got {err}"
        );
    }

    #[test]
    fn otherwise_is_a_value_not_a_keyword() {
        // The Prelude binds `otherwise = True`, so it is readable and usable
        // away from a guard. A user REDEFINITION is `Ambiguous occurrence`
        // in GHC 9.10.3 (measured), so §5.6.2's escape hatch names the module
        // it hides the name from.
        assert!(bool_of("", "otherwise"));
        assert!(
            bool_of(
                "import Prelude hiding (otherwise); otherwise = false;",
                "otherwise"
            ) == false
        );
    }

    #[test]
    fn guards_combine_with_argument_patterns() {
        let decls = "f (Just x) | x > 2.0 = 10.0 | otherwise = 0.0; f Nothing = 99.0;";
        assert_float(decls, "f (Just 3.0)", 10.0);
        assert_float(decls, "f (Just 1.0)", 0.0);
        assert_float(decls, "f Nothing", 99.0);
    }

    #[test]
    fn where_scopes_over_a_guarded_equation() {
        assert_float(
            "f x | x > 0.0 = x + y | otherwise = 0.0 where { y = 10.0; };",
            "f 1.0",
            11.0,
        );
    }
}

/// Haskell 2010 §4.4.3.1 — patterns in function arguments.
///
/// `f 0.0 = …; f x = …` matches the equations in source order; the desugar pass
/// builds that as a chain of `case` arms over the formal parameters.
mod argument_patterns {
    use super::*;

    #[test]
    fn patterns_in_function_arguments() {
        let decls = "f 0.0 = 1.0; f x = x;";
        // The first equation wins for 0.0; the variable equation covers the
        // rest. Both directions are asserted, so a group that always took the
        // first (or the last) equation fails.
        assert_float(decls, "f 0.0", 1.0);
        assert_float(decls, "f 3.0", 3.0);
    }

    #[test]
    fn equations_are_tried_in_source_order() {
        // `f 0.0 0.0`, then `f 0.0 y`, then the catch-all — each more general
        // than the last, so a wrong order changes every answer.
        let decls = "f 0.0 0.0 = 1.0; f 0.0 y = 2.0; f x y = x + y;";
        assert_float(decls, "f 0.0 0.0", 1.0);
        assert_float(decls, "f 0.0 5.0", 2.0);
        assert_float(decls, "f 5.0 6.0", 11.0);
    }

    #[test]
    fn constructor_patterns_in_arguments() {
        let decls = "f Nothing = 1.0; f (Just x) = x;";
        assert_float(decls, "f Nothing", 1.0);
        assert_float(decls, "f (Just 3.0)", 3.0);
    }

    #[test]
    fn wildcard_and_integer_patterns_in_arguments() {
        assert_float("f 0 = 1.0; f 1 = 2.0; f _ = 3.0;", "f 1", 2.0);
        assert_float("f 0 = 1.0; f 1 = 2.0; f _ = 3.0;", "f 7", 3.0);
    }

    #[test]
    fn an_incomplete_pattern_group_is_rejected() {
        // Only `Just` is covered, so `Nothing` has no equation: Haskell 2010
        // calls that a non-exhaustive pattern match and so must this compiler.
        let err = error_of("f (Just x) = x;", "f Nothing");
        assert!(
            err.to_string().contains("non-exhaustive"),
            "expected a non-exhaustive diagnostic, got {err}"
        );
    }

    #[test]
    fn equations_must_agree_on_arity() {
        let err = error_of("f 0.0 = 1.0; f x y = x;", "f 1.0");
        assert!(
            err.to_string().contains("argument pattern"),
            "expected an arity diagnostic, got {err}"
        );
    }
}

/// Haskell 2010 §4.4.1 — a standalone type signature attached to the binding(s)
/// that follow it.
mod standalone_signatures {
    use super::*;

    #[test]
    fn standalone_type_signature() {
        assert_float("f :: Double -> Double;\nf x = x;", "f 2.0", 2.0);
    }

    #[test]
    fn standalone_signature_types_the_parameters() {
        // The signature is a real constraint, not decoration: `Int -> Int`
        // makes the arithmetic integer arithmetic, so the result is an `Int`.
        assert_int("f :: Int -> Int;\nf x = x + 1;", "f 1", 2);
        // WITHOUT the signature the definition generalizes to
        // `forall a. Num a => a -> a` (GHC 9.10.3 measures exactly that), and at
        // `f 1` in a printing position the ambiguous `Num a` takes
        // `default (Integer, Double)`'s first entry. So this is `Integer`, not
        // `Int`: the earlier assertion pinned one track where the language
        // leaves it open.
        let world = eval("f x = x + 1;", "f 1").expect("the source must compile and run");
        assert_eq!(
            integral(&world, &out_value(&world)),
            2,
            "an unconstrained `f x = x + 1` is `Num`-polymorphic, defaulted to Integer at use"
        );
    }

    #[test]
    fn standalone_signature_attaches_to_a_later_binding() {
        // The signature precedes its binding, separated by another declaration.
        assert_float(
            "f :: Double -> Double;\ng = 5.0;\nf x = x + g;",
            "f 1.0",
            6.0,
        );
    }

    #[test]
    fn standalone_signature_attaches_to_an_equation_group() {
        let decls = "f :: Double -> Double;\nf 0.0 = 1.0; f x = x;";
        assert_float(decls, "f 0.0", 1.0);
        assert_float(decls, "f 3.0", 3.0);
    }

    #[test]
    fn standalone_signature_attaches_to_a_guarded_group() {
        let decls = "f :: Double -> Double;\nf x | x > 0.0 = 1.0 | otherwise = 2.0;";
        assert_float(decls, "f 1.0", 1.0);
        assert_float(decls, "f (0.0 - 1.0)", 2.0);
    }

    #[test]
    fn standalone_signature_needs_no_semicolon() {
        // Haskell layout: the signature ends where the next declaration begins.
        assert_float("f :: Double -> Double\nf x = x + 1.0\n", "f 1.0", 2.0);
    }

    #[test]
    fn a_signature_without_a_binding_declares_nothing() {
        // Nothing binds `g`, so the declaration is inert; the program still
        // compiles and evaluates its own expression.
        assert_float("g :: Double -> Double;", "1.0", 1.0);
    }
}

/// Haskell 2010 §3.5 — operator sections, as a REGRESSION guard.
///
/// Sections already worked before this task (they landed with the fixity
/// work); these assertions pin them so the desugar pass cannot regress them.
mod operator_sections {
    use super::*;

    #[test]
    fn operator_section_right() {
        // `(+ 1.0)` ≡ `\x -> x + 1.0`.
        assert_float("", "(+ 1.0) 2.0", 3.0);
    }

    #[test]
    fn operator_section_left() {
        // `(1.0 +)` ≡ `\x -> 1.0 + x`.
        assert_float("", "(1.0 +) 2.0", 3.0);
    }

    #[test]
    fn sections_keep_their_operand_order() {
        // Subtraction is not commutative, so the order pins which side the
        // operand took: `(10.0 -)` is `\x -> 10.0 - x` = 7.0, `(- 3.0)` (unary
        // negation, not a section) differs. The left section is the
        // discriminating case.
        assert_float("", "(10.0 -) 3.0", 7.0);
    }

    #[test]
    fn sections_are_usable_as_values() {
        assert_float("inc = (+ 1.0);", "inc 41.0", 42.0);
    }
}

/// Equation ORDER and backtracking, the subtle half of Haskell 2010 §4.4.3.1.
///
/// Equations are tried in source order and each is matched argument by argument;
/// a failure anywhere in one equation falls through to the NEXT equation, from
/// its FIRST argument. A column-by-column reading (match every equation's first
/// pattern, then every second) gives different answers once a catch-all equation
/// is interleaved with more specific ones.
mod equation_order {
    use super::*;

    #[test]
    fn a_catch_all_equation_keeps_its_place_in_the_order() {
        // `f x y = x + y` is written LAST but its first argument is a variable,
        // so it must still apply to every first argument except those consumed
        // earlier — including 0.0, which the first two equations only cover for
        // their SECOND argument.
        let decls = "f 0.0 0.0 = 1.0; f 0.0 2.0 = 3.0; f x y = x + y;";
        assert_float(decls, "f 0.0 0.0", 1.0);
        assert_float(decls, "f 0.0 2.0", 3.0);
        // Not covered by either literal equation, so the catch-all runs.
        assert_float(decls, "f 0.0 5.0", 5.0);
        assert_float(decls, "f 5.0 6.0", 11.0);
    }

    #[test]
    fn a_narrower_equation_wins_over_a_later_general_one() {
        // The reverse order: the general equation comes first, so the specific
        // one is unreachable (Haskell warns about that; it does not warn about
        // the order above). The computed value proves which equation ran.
        let decls = "f x y = x + y; f 0.0 0.0 = 1.0;";
        assert_float(decls, "f 0.0 0.0", 0.0);
    }

    #[test]
    fn equations_match_their_own_arguments_in_order() {
        // Two arguments, each equation pinning a different one: Haskell tries
        // `f 0.0 y` first (it covers 0.0 in the first position) and only then
        // `f x 0.0`.
        let decls = "f 0.0 y = 10.0 + y; f x 0.0 = 20.0 + x; f x y = x + y;";
        assert_float(decls, "f 0.0 0.0", 10.0);
        assert_float(decls, "f 1.0 0.0", 21.0);
        assert_float(decls, "f 1.0 2.0", 3.0);
    }

    #[test]
    fn a_where_block_belongs_to_its_own_equation() {
        // Each equation's `where` scopes over that equation only.
        let decls = "f 0.0 = y where { y = 10.0; }; f x = x;";
        assert_float(decls, "f 0.0", 10.0);
        assert_float(decls, "f 5.0", 5.0);
    }
}

/// The PRODUCTION path: `compile()` of a `main : IO ()` program.
///
/// Every module above asserts through `compile_eval` (a definition list plus a
/// value expression). That surface shares the parser, desugar and inference with
/// `compile`, but not the *entry*: `compile` runs a `main : IO ()` action to
/// completion. A desugaring bug that changes the shape of a top-level `Decl`
/// (`params` vs a λ-nest) can work on one and break the other, so each construct
/// this task added is asserted here as a real program whose `stdout` is checked.
///
/// Definitions here mostly use a distinctive name (`dbl`, not `f`): the
/// `f`/`m`/`return` collisions that used to break this path are OD-9, closed by
/// capture-avoiding method instantiation — see
/// [`capture_avoiding_instantiation`].
mod io_program_path {
    use super::*;
    use crate::ffi::ForeignRegistry;
    use crate::run_on_stack;

    /// Compile and run a `main : IO ()` program, returning its `stdout`.
    ///
    /// The run happens on a grown stack: the lazy `IO` interpreter nests one
    /// `bind` per `do` statement, which exceeds libtest's default 2 MiB thread
    /// stack in a debug build.
    fn run_stdout(body: &str) -> Vec<String> {
        run_stdout_of("dbl", body)
    }

    /// Like [`run_stdout`], with the definition the `main` calls named
    /// explicitly — the OD-9 cases need a definition literally named `f`/`m`.
    fn run_stdout_of(name: &str, body: &str) -> Vec<String> {
        let src = format!(
            "{body}\nmain = do {{ write (Just (show (({name} 1.5) :: Double))) stdout; return () }};\n"
        );
        run_on_stack(16 << 20, move || {
            let mut runner = crate::ProgramRunner::<f32, 256>::from_source(
                &src,
                crate::WorldConfig {
                    ffi: Some(ForeignRegistry::new()),
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("program must compile: {e}\nsource:\n{src}"));
            runner
                .run()
                .unwrap_or_else(|e| panic!("run must succeed: {e}\nsource:\n{src}"));
            runner.stdout().to_vec()
        })
    }

    #[test]
    fn a_plain_parameterised_definition_runs() {
        // The controller's regression: `f x = x` became unusable on this path.
        assert_eq!(run_stdout("dbl x = x;"), ["1.5"]);
    }

    #[test]
    fn function_guards_run() {
        // 1.5 takes the first alternative; the `otherwise` fallback is exercised
        // by the value, not merely parsed.
        assert_eq!(
            run_stdout("dbl x | x > 0.0 = 1.0 | otherwise = 2.0;"),
            ["1.0"]
        );
        assert_eq!(
            run_stdout("dbl x | x > 2.0 = 1.0 | otherwise = 2.0;"),
            ["2.0"]
        );
    }

    #[test]
    fn argument_patterns_run() {
        // The literal equation matches (1.5 is not 0.0, so the variable
        // equation runs); a 0.0 call takes the literal one.
        assert_eq!(run_stdout("dbl 0.0 = 42.0; dbl x = x;"), ["1.5"]);
        assert_eq!(
            run_on_stack(16 << 20, || {
                let src = "dbl 0.0 = 42.0; dbl x = x;\n\
                           main = do { write (Just (show ((dbl 0.0) :: Double))) stdout; return () };";
                let mut r = crate::ProgramRunner::<f32, 256>::from_source(
                    src,
                    crate::WorldConfig {
                        ffi: Some(ForeignRegistry::new()),
                        ..Default::default()
                    },
                )
                .unwrap();
                r.run().unwrap();
                r.stdout().to_vec()
            }),
            ["42.0"]
        );
    }

    #[test]
    fn a_standalone_signature_run() {
        let src = "dbl :: Double -> Double;\n\
                   dbl x = x;\n\
                   main = do { write (Just (show ((dbl 1.5) :: Double))) stdout; return () };";
        assert_eq!(
            run_on_stack(16 << 20, || {
                let mut r = crate::ProgramRunner::<f32, 256>::from_source(
                    src,
                    crate::WorldConfig {
                        ffi: Some(ForeignRegistry::new()),
                        ..Default::default()
                    },
                )
                .unwrap();
                r.run().unwrap();
                r.stdout().to_vec()
            }),
            ["1.5"]
        );
    }

    #[test]
    fn where_capture_runs() {
        // The `where` binding reads the definition's own parameter.
        assert_eq!(run_stdout("dbl x = g where { g = x + 1.0; };"), ["2.5"]);
    }

    #[test]
    fn a_where_bound_function_runs() {
        // A `where`-bound FUNCTION (not a plain value) takes its own parameter
        // and closes over the enclosing one — the shape that exercises the
        // local-function lowering on this path.
        assert_eq!(run_stdout("dbl x = g 1.0 where { g y = y + x; };"), ["2.5"]);
        // ... including a sibling `where` binding, which is not a parameter.
        assert_eq!(
            run_stdout("dbl x = g 10.0 where { g y = y * h; h = x + 1.0; };"),
            ["25.0"]
        );
    }

    #[test]
    fn argument_patterns_with_a_where_block_run() {
        assert_eq!(
            run_stdout("dbl 0.0 = y where { y = 42.0; }; dbl x = x;"),
            ["1.5"]
        );
    }

    #[test]
    fn a_two_equation_guard_group_runs() {
        assert_eq!(
            run_stdout("dbl x | x > 0.5 = 10.0 | x > 2.0 = 20.0 | otherwise = 30.0;"),
            ["10.0"]
        );
    }

    /// OD-9 regression pin. The Prelude's `Monad IO` instance is spelled
    /// `bind m f = …`; before capture-avoiding instantiation, inlining that
    /// body made a top-level user definition named `f` (or `m`) resolve to the
    /// METHOD PARAMETER's slot instead of the user's own definition, so the
    /// program faulted at run time (`arithmetic operand is absent`, `thunk body
    /// produced no result`) or was rejected (`field projection requires a
    /// record`, `` `main` is not an executable `IO ()` action ``).
    ///
    /// The fix renames each instance method's own parameters to fresh
    /// `$`-prefixed names before the body enters the caller, so a method
    /// parameter can never capture a caller's identifier. Every colliding name
    /// below must therefore now compute the value its own body defines.
    #[test]
    fn name_collisions_with_method_parameters_now_work() {
        // The baseline: a non-colliding name was always fine.
        assert_eq!(run_stdout("dbl x = x;"), ["1.5"]);
        // OD-9's two statement-shaped collisions: a user definition named `f`
        // and one named `m`. Each prints the value its own body computes
        // (1.5 + 1.0 = 2.5), which is unreachable if the method parameter
        // captures it.
        assert_eq!(run_stdout_of("f", "f x = x + 1.0;"), ["2.5"]);
        assert_eq!(run_stdout_of("m", "m x = x + 1.0;"), ["2.5"]);
        // `return` is the third colliding spelling: the `Monad` result-directed
        // method is also named `return`, and its own parameter must not capture
        // the user's definition. A user `return` beside the Prelude's is
        // `Ambiguous occurrence` in GHC 9.10.3 (measured), so §5.6.2's `hiding`
        // is what makes the redefinition legal.
        let src = "import Prelude hiding (return);\n\
                   return x = x + 1.0;\n\
                   main = write (Just (show ((return 1.5) :: Double))) stdout;\n";
        let out = run_on_stack(16 << 20, move || {
            crate::ProgramRunner::<f32, 256>::from_source(
                src,
                crate::WorldConfig {
                    ffi: Some(ForeignRegistry::new()),
                    ..Default::default()
                },
            )
            .and_then(|mut r| r.run().map(|()| r.stdout().to_vec()))
            .map_err(|e| e.to_string())
        });
        assert_eq!(out.expect("a user `return` definition must work"), ["2.5"]);
    }
}

/// OD-9: capture-avoiding instantiation of class method bodies.
///
/// An instance method body is spliced into the caller's expression, so the
/// method's OWN parameter names become caller-visible identifiers. The Prelude
/// spells `instance Monad IO` as `bind m f = …`, which made a user's top-level
/// `f`/`m` resolve to the method parameter instead of their own definition.
///
/// Every test below asserts a COMPUTED value that is DIFFERENT under the
/// defective reading, and each is pinned on both value surfaces: `compile_eval`
/// (the expression surface) and `compile()` + `run()` (the `main : IO ()`
/// surface, where the `do`/`bind` desugaring is what triggers the collision).
mod capture_avoiding_instantiation {
    use crate::ffi::ForeignRegistry;

    /// The `stdout` of a `main : IO ()` program, run on a grown stack (the lazy
    /// `IO` interpreter nests one `bind` frame per `do` statement).
    fn stdout_of(src: &str) -> Vec<String> {
        let src = src.to_string();
        crate::run_on_stack(16 << 20, move || {
            let mut runner = crate::ProgramRunner::<f32, 256>::from_source(
                &src,
                crate::WorldConfig {
                    ffi: Some(ForeignRegistry::new()),
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("program must compile: {e}\nsource:\n{src}"));
            runner
                .run()
                .unwrap_or_else(|e| panic!("run must succeed: {e}\nsource:\n{src}"));
            runner.stdout().to_vec()
        })
    }

    #[test]
    fn user_def_named_f_is_usable() {
        // `f` collides with `bind m f`'s second parameter. Under the defect the
        // IO path faults (`arithmetic operand is absent`) before printing.
        assert_eq!(
            stdout_of(
                "f x = x + 1.0;\n\
                 main = do { write (Just (show ((f 1.0) :: Double))) stdout; return () };"
            ),
            ["2.0"]
        );
        // The same definition on the value surface, where `do` is absent: this
        // proves the collision is about the METHOD PARAMETER, not about `do`.
        assert_eq!(super::float_of("f x = x + 1.0;", "f 1.0"), 2.0);
    }

    #[test]
    fn user_def_named_m_is_usable() {
        // `m` is `bind`'s FIRST parameter. Under the defect the IO path exhausts
        // the value track (`thunk body produced no result`).
        assert_eq!(
            stdout_of(
                "m x = x + 1.0;\n\
                 main = do { write (Just (show ((m 1.0) :: Double))) stdout; return () };"
            ),
            ["2.0"]
        );
        assert_eq!(super::float_of("m x = x + 1.0;", "m 1.0"), 2.0);
    }

    #[test]
    fn user_def_named_return_is_usable() {
        // `return` is the result-directed `Monad` method, and its own parameter
        // is `x`. The user's `return` must compute its own value; the METHOD's
        // `x` must not capture a caller's `x`.
        //
        // A source that names a top-level `x` AND keeps a `return ()` tail is
        // well-typed Haskell (the method's `x` binds the element, the top-level
        // `x` is just an unused function), so it must RUN. Pre-fix it failed at
        // run time with `` `main` must have type `IO ()`: the final action's
        // result is not `()` ``: the method parameter `x` resolved to the user's
        // top-level `x`, so the `IO` record the instance builds was the wrong
        // shape and `return ()` produced a non-unit action.
        assert_eq!(
            stdout_of(
                "x q = q * 2.0;\n\
                 main = do { write (Just \"a\") stdout; write (Just \"b\") stdout; return () };"
            ),
            ["a", "b"]
        );
        // The user's own `return` definition still computes its own value inside
        // a `do` block (two statements, so `bind` is instantiated around it).
        // DEFERRED (OD-158): a user `return` beside the Prelude's IS
        // `Ambiguous occurrence` in GHC 9.10.3 (measured), so §5.6.2's
        // `hiding (return)` is what makes the redefinition legal — but rill
        // then loses `return` inside the surrounding `do` block as well, which
        // GHC keeps. The `do` desugaring names `>>=`/`return` as MODULE entities
        // and they must be built-in syntax independent of scope (OD-158), so the
        // assertion is disabled until that lands rather than pinning a wrong
        // reading.
        // `float_of` takes the declarations as a SOURCE, so the same §5.6.2
        // rule applies: a user `return` needs the import to hide the Prelude's.
        assert_eq!(
            super::float_of(
                "import Prelude hiding (return); return x = x + 1.0;",
                "return 1.0"
            ),
            2.0
        );
    }

    #[test]
    fn user_params_named_like_method_params() {
        // A user definition whose OWN name AND parameter are spelled like a
        // `Monad` method parameter. `f m = m + 1.0` applied to 3.0 is 4.0 only if
        // the user's `m` keeps its own binding; under the defect the body's `m`
        // resolved to `bind`'s parameter slot and the run faulted.
        assert_eq!(
            stdout_of(
                "f m = m + 1.0;\n\
                 main = do { write (Just (show ((f 3.0) :: Double))) stdout; return () };"
            ),
            ["4.0"]
        );
        assert_eq!(super::float_of("f m = m + 1.0;", "f 3.0"), 4.0);
        // The mirror image: the definition is `m` and the parameter `f`.
        assert_eq!(
            stdout_of(
                "m f = f + 1.0;\n\
                 main = do { write (Just (show ((m 3.0) :: Double))) stdout; return () };"
            ),
            ["4.0"]
        );
        assert_eq!(super::float_of("m f = f + 1.0;", "m 3.0"), 4.0);
        // A definition with TWO parameters named after the two `bind`
        // parameters: both must keep their own bindings, so the sum is 7.0 and
        // not a re-application of one to the other.
        assert_eq!(
            stdout_of(
                "add m f = m + f;\n\
                 main = do { write (Just (show ((add 3.0 4.0) :: Double))) stdout; return () };"
            ),
            ["7.0"]
        );
        assert_eq!(super::float_of("add m f = m + f;", "add 3.0 4.0"), 7.0);
    }

    #[test]
    fn method_called_with_colliding_local() {
        // A user definition named `f` used as a first-class VALUE inside a `do`
        // block: `let g = f in g 1.0` must apply the user's `f` (1.0 + 1.0 =
        // 2.0). Under the defect the reference resolved to `bind`'s parameter
        // slot and the run faulted with `arithmetic operand is absent`.
        assert_eq!(
            stdout_of(
                "f x = x + 1.0;\n\
                 main = do { let { g = f }; write (Just (show ((g 1.0) :: Double))) stdout; return () };"
            ),
            ["2.0"]
        );
        // The mirror image with `m`, whose defective diagnostic is `thunk body
        // produced no result`.
        assert_eq!(
            stdout_of(
                "m x = x + 1.0;\n\
                 main = do { let { u = m }; write (Just (show ((u 1.0) :: Double))) stdout; return () };"
            ),
            ["2.0"]
        );
        // A genuine class-method call with a COLLIDING local argument: `fmap`'s
        // instance body is `map g xs`, so the caller's lambda parameter named
        // `g` sits where the method parameter `g` would be. The lambda triples
        // its argument, so the result is 6.0 — a captured `g` (the method's own
        // parameter) would project a different function.
        assert_eq!(
            stdout_of(
                "main = do { write (Just (show ((\
                   case fmap (\\g -> g * 3.0) (Just 2.0) of { Nothing -> 0.0; Just v -> v }\
                 ) :: Double))) stdout; return () };"
            ),
            ["6.0"]
        );
        assert_eq!(
            super::float_of(
                "",
                "case fmap (\\g -> g * 3.0) (Just 2.0) of { Nothing -> 0.0; Just v -> v }"
            ),
            6.0
        );
    }
}
