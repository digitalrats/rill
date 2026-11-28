//! Operator syntax: the forms Haskell 2010 gives an operator.
//!
//! §4.4.3.1 makes an equation head `funlhs → pat varop pat`, and §3.4 makes the
//! same rewrite in expressions (`e1 qop e2` IS `(qop) e1 e2`). So
//! `a <+> b = e` and `(<+>) a b = e` are the SAME binding.
//!
//! The rule is total for exactly TWO atom operands, which is why it needs no
//! fixity table: there is nothing to group. GHC 9.10.3 measures a chain and a
//! head-with-arguments as PATTERN errors (see the tests below).

#[path = "../tests/common/mod.rs"]
mod common;
use common::*;

/// H2010 §4.4.3.1: `a <+> b = e` IS `(<+>) a b = e`.
#[test]
fn infix_equation_equals_prefix_equation() {
    let infix = "a <+> b = a * 10 + b;";
    let prefix = "(<+>) a b = a * 10 + b;";
    let i = eval(infix, "1 <+> 2 :: Int").unwrap();
    let p = eval(prefix, "1 <+> 2 :: Int").unwrap();
    assert_int(&i, &out_value(&i), 12);
    assert_int(&p, &out_value(&p), 12);
}

/// The backtick spelling is the same rule (H2010 §3.4).
#[test]
fn infix_equation_with_a_backtick_name() {
    let w = eval("a `plus` b = a + b;", "1 `plus` 2 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 3);
}

/// The shape an instance body needs: a method defined by an infix equation.
/// GHC 9.10.3 prints `T` for this program (measured, with
/// `import Prelude hiding ((+))`).
#[test]
fn infix_equation_with_a_class_method() {
    let decls = "data T = T;\n\
        instance Num T where {\n\
            a + b = T; a - b = T; a * b = T;\n\
            negate a = T; abs a = T; signum a = T; fromInteger n = T;\n\
        }";
    let w = eval(decls, "T + T").unwrap();
    assert!(matches!(out_value(&w), crate::arena::Value::Sum(0, _)));
}

/// THREE operands are NOT expressible as an infix equation. GHC 9.10.3:
/// `Parse error in pattern: x + y`. Fixity is irrelevant — the rule only ever
/// has two atom operands.
#[test]
fn a_chain_on_the_lhs_is_a_pattern_error() {
    let err = match eval("x + y * z = 1 :: Int;", "0") {
        Ok(_) => panic!("a chain on the LHS must be rejected"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("pattern"), "got: {err}");
}

/// A head that already has argument patterns cannot become infix:
/// `f x + y = e` is `Parse error in pattern: f` in GHC 9.10.3.
#[test]
fn an_operator_after_arguments_is_a_pattern_error() {
    let err = match eval("f x + y = 1 :: Int;", "0") {
        Ok(_) => panic!("an operator after argument patterns must be rejected"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("pattern"), "got: {err}");
}
