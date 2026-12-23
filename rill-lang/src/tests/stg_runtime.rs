//! STG runtime primitive tests: numeric tracks, comparison, show, literals,
//! faults, and execution-time parameter reads.

use crate::backend::stg::materialize::{
    double_payload, int_payload, materialized_text, MaterializedValue,
};
use crate::program::WorldConfig;
use crate::test_runner::TestRunner;

fn runner(decls: &str, expr: &str) -> TestRunner<f32, 256> {
    TestRunner::<f32, 256>::from_source(decls, expr, crate::Mode::Complete, WorldConfig::default())
        .unwrap_or_else(|e| panic!("compile failed: {e}\nsrc: {decls}\n{expr}"))
}

fn eval_int(decls: &str, expr: &str) -> i64 {
    let mut r = runner(decls, expr);
    let v = r
        .eval("entry")
        .unwrap_or_else(|e| panic!("eval `{expr}`: {e:?}"));
    let m = r
        .materialize(v)
        .unwrap_or_else(|e| panic!("materialize `{expr}`: {e:?}"));
    int_payload(&m).unwrap_or_else(|| panic!("expected Int, got {m:?}"))
}

fn eval_double(decls: &str, expr: &str) -> f64 {
    let mut r = runner(decls, expr);
    let v = r
        .eval("entry")
        .unwrap_or_else(|e| panic!("eval `{expr}`: {e:?}"));
    let m = r
        .materialize(v)
        .unwrap_or_else(|e| panic!("materialize `{expr}`: {e:?}"));
    double_payload(&m).unwrap_or_else(|| panic!("expected Double, got {m:?}"))
}

fn eval_text(decls: &str, expr: &str) -> String {
    let mut r = runner(decls, expr);
    let v = r.eval("entry").expect("eval");
    let m = r.materialize(v).expect("materialize");
    materialized_text(&m).unwrap_or_else(|| panic!("expected String, got {m:?}"))
}

fn eval_bool(decls: &str, expr: &str) -> bool {
    let mut r = runner(decls, expr);
    let v = r
        .eval("entry")
        .unwrap_or_else(|e| panic!("eval `{expr}`: {e:?}"));
    let m = r
        .materialize(v)
        .unwrap_or_else(|e| panic!("materialize `{expr}`: {e:?}"));
    match m {
        MaterializedValue::Sum(1, _) => true,
        MaterializedValue::Sum(0, _) => false,
        other => panic!("expected Bool, got {other:?}"),
    }
}

#[test]
fn stg_numeric_arithmetic_tracks() {
    assert_eq!(eval_int("", "(1 :: Int) + (2 :: Int)"), 3);
    assert_eq!(eval_int("", "(9223372036854775807 :: Int) + 1"), i64::MIN);
    assert_eq!(eval_int("", "(4 :: Int) * (5 :: Int)"), 20);
    assert_eq!(eval_int("", "(7 :: Int) - 10"), -3);
    // Integer is exact beyond 64 bits.
    {
        let mut r = runner("", "123456789012345678901234567890 :: Integer");
        let v = r.eval("entry").expect("eval");
        let m = r.materialize(v).expect("materialize");
        let n = crate::backend::stg::materialize::integer_bigint(&m).expect("Integer");
        assert!(
            n > num_bigint::BigInt::from(i64::MAX),
            "exact big integer: {n}"
        );
    }
    assert_eq!(eval_int("", "abs ((-3) :: Int)"), 3);
    assert_eq!(eval_int("", "signum ((-3) :: Int)"), -1);
    assert_eq!(eval_double("", "-(1.5 :: Double)"), -1.5);
    assert_eq!(eval_double("", "abs (-2.5 :: Double)"), 2.5);
    assert_eq!(eval_double("", "recip (2.0 :: Double)"), 0.5);
    assert_eq!(eval_double("", "(1.0 :: Double) / 4.0"), 0.25);
    // quot/rem truncate; div/mod floor (Report §6.4.2).
    assert_eq!(eval_int("", "(-7 :: Int) `quot` 2"), -3);
    assert_eq!(eval_int("", "(-7 :: Int) `rem` 2"), -1);
    assert_eq!(eval_int("", "(-7 :: Int) `div` 2"), -4);
    assert_eq!(eval_int("", "(-7 :: Int) `mod` 2"), 1);
    // Division by zero faults cleanly.
    let mut r = runner("", "(1 :: Int) `quot` 0");
    assert!(r.eval("entry").is_err(), "division by zero must fault");
}

#[test]
fn stg_comparison_and_literal_tests() {
    assert!(eval_bool("", "(1 :: Int) < 2"));
    assert!(!eval_bool("", "(2 :: Int) < 1"));
    assert!(eval_bool("", "(1 :: Int) == 1"));
    assert!(eval_bool("", "'a' < 'b'"));
    assert!(eval_bool("", "'a' == 'a'"));
    assert!(!eval_bool(
        "",
        "(0.0 / 0.0 :: Double) == (0.0 / 0.0 :: Double)"
    ));
    assert!(!eval_bool("", "(0.0 / 0.0 :: Double) < 1.0"));
    // Literal pattern tests use structural comparison.
    assert_eq!(eval_int("f 1 = 0; f 2 = 1; f _ = 2", "f 2"), 1);
}

#[test]
fn stg_show_and_integer_tag() {
    assert_eq!(eval_text("", "show (42 :: Int)"), "42");
    assert_eq!(eval_text("", "show (-7 :: Int)"), "-7");
    assert_eq!(eval_text("", "show (3.5 :: Double)"), "3.5");
    assert_eq!(
        eval_text("", "show (123456789012345678901234567890 :: Integer)"),
        "123456789012345678901234567890"
    );
    assert_eq!(eval_text("", "show (1.0 :: Double)"), "1.0");
}

#[test]
fn stg_fault_and_error_message() {
    let mut r = runner("", "error \"boom\"");
    match r.eval("entry") {
        Err(crate::ir::Fault::User { message }) => assert_eq!(message, "boom"),
        other => panic!("expected `error \"boom\"` to fault, got {other:?}"),
    }
}

#[test]
fn stg_buffer_builtins_via_registry() {
    // `bufferFromDouble` is a leaf registry builtin over `Value::Buffer`.
    let mut r = runner("import Rill", "bufferFromDouble 2.0");
    let v = r.eval("entry").expect("eval bufferFromDouble");
    let m = r.materialize(v).expect("materialize");
    match m {
        MaterializedValue::Buffer(samples) => {
            assert_eq!(samples.len(), 256, "a buffer is a whole block");
            assert!(
                samples.iter().all(|s| *s == 2.0),
                "bufferFromDouble fills every sample"
            );
        }
        other => panic!("expected Buffer, got {other:?}"),
    }

    // `arrayFromBuffer` snapshots the live block into an immutable array: the
    // array bridge symbol runs through the registry on STG too.
    let mut r = runner(
        "import Rill\nimport Data.Array",
        "arrayFromBuffer (bufferFromDouble 2.0)",
    );
    let v = r.eval("entry").expect("eval arrayFromBuffer");
    let m = r.materialize(v).expect("materialize");
    match m {
        MaterializedValue::Sum(0, fields) if fields.len() == 4 => {
            let elems = match fields.get(3) {
                Some(MaterializedValue::ArrayHash(elems)) => elems,
                other => panic!("expected ArrayHash payload, got {other:?}"),
            };
            assert_eq!(elems.len(), 256, "one array element per block sample");
            assert!(
                elems.iter().all(|e| matches!(
                    e,
                    MaterializedValue::Sum(0, fields)
                        if fields.len() == 1
                            && matches!(&fields[0], MaterializedValue::DoubleHash(f) if *f == 2.0)
                )),
                "every array element is the lifted sample 2.0"
            );
        }
        other => panic!("expected GHC-shape Array constructor, got {other:?}"),
    }
}

#[test]
fn stg_read_param_at_execution() {
    let mut r = runner("x = ?level * 2.0", "x");
    r.vm_mut()
        .set_param("level", rill_core::traits::ParamValue::Float(1.5));
    let v = r.eval("entry").expect("eval");
    let m = r.materialize(v).expect("materialize");
    assert_eq!(double_payload(&m), Some(3.0), "got {m:?}");

    r.vm_mut()
        .set_param("level", rill_core::traits::ParamValue::Float(4.0));
    let v = r.eval("entry").expect("eval");
    let m = r.materialize(v).expect("materialize");
    assert_eq!(double_payload(&m), Some(8.0), "got {m:?}");
}
