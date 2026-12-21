//! A product (`data P = P { … }`) must be CONSTRUCTIBLE and MATCHABLE: the value
//! its constructor builds has to be the shape its pattern destructures.
//!
//! Measured on the tree before this file: `data P = P { x: Double }` built a
//! TAGLESS value, while `ValueMatch`/`BranchCtor` read a constructor TAG. (That
//! second representation, `Value::Record`, has since been removed: a product is
//! `Value::Sum(0, fields)` like every other constructor, so there is one shape
//! to read and no tag/field disagreement to have.) `f (P r) = 1.0` therefore passed (the body never reads `r`) while
//! `f (P r) = r` silently produced no value and the first use of it faulted
//! with "operand is absent". `data S = MkS Double` — the same program as a
//! one-constructor sum — worked, so the defect was the representation, not the
//! matcher.
//!
//! GHC 9.10.3 answers `3.0` for every case below.

use crate::ffi::ForeignRegistry;
use crate::mode::Mode;

/// Evaluate `expr` with `decls` in scope and return the rendered result.
fn value_of(decls: &str, expr: &str) -> String {
    let ir = crate::compile_eval::<f32, 256>(decls, expr, Mode::Complete)
        .unwrap_or_else(|e| panic!("must compile: {e}\nsrc:\n{decls}\n{expr}"));
    let mut world = crate::vm::Vm::<f32, 256>::new(crate::WorldConfig {
        ffi: Some(ForeignRegistry::new()),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut world).unwrap_or_else(|e| panic!("must run: {e}"));
    let r = world.result().expect("a result");
    let value = world.arena().get(r).expect("live result");
    // The LIFTED scalars are constructors (`I#`/`D#`), so a scalar result is
    // rendered from its payload. Anything else keeps its own `Debug` form — the
    // tests here assert on product/sum SHAPES too (`Just`, `Cons`, a user
    // `data`), and those must not be flattened into numbers.
    use crate::arena::Value;
    let payload_of = |want_double: bool, v: &Value<f32>| -> Option<String> {
        if let Value::Sum(_, fields) = v {
            match fields.first().and_then(|r| world.arena().get(*r)) {
                Some(Value::DoubleHash(f)) if want_double => Some(format!("Double({f:?})")),
                Some(Value::IntHash(i)) if !want_double => Some(format!("Int({i})")),
                _ => None,
            }
        } else {
            None
        }
    };
    payload_of(true, value)
        .or_else(|| payload_of(false, value))
        .unwrap_or_else(|| format!("{value:?}"))
}

#[test]
fn a_product_pattern_binds_its_field() {
    assert_eq!(
        value_of(
            "data P = P { x :: Double };",
            "case (P { x = 7.0 }) of { P r -> r }"
        ),
        "Double(7.0)"
    );
}

#[test]
fn a_product_pattern_binds_every_field_in_order() {
    assert_eq!(
        value_of(
            "data P = P { a :: Double, b :: Double };",
            "case (P { a = 1.0, b = 2.0 }) of { P x y -> x + y }"
        ),
        "Double(3.0)"
    );
}

#[test]
fn a_pair_pattern_binds_both_halves() {
    // A tuple's TYPE is `Tuple2` and its CONSTRUCTOR is `(,)` — two names for
    // two entities, exactly as `Maybe`/`Just` are (Haskell 2010 §3.8: "The
    // constructor for an n-tuple is denoted by `(,…,)`"). So a tuple pattern is
    // spelled `(a, b)`, NOT `Tuple2 a b`: measured on GHC 9.10.3, the latter is
    // `Not in scope: data constructor 'Tuple2'` while the former evaluates to
    // `3.0`.
    assert_eq!(
        value_of("", "case ((1.0, 2.0)) of { (a, b) -> a + b }"),
        "Double(3.0)"
    );
    assert_eq!(
        value_of("f (a, b) = a + b;", "f ((3.0, 4.0))"),
        "Double(7.0)"
    );
}

#[test]
fn a_single_constructor_sum_is_unchanged() {
    // The control: a one-constructor SUM worked before and must still work.
    assert_eq!(
        value_of("data S = MkS Double;", "case (MkS 5.0) of { MkS r -> r }"),
        "Double(5.0)"
    );
}

#[test]
fn a_multi_constructor_sum_is_unchanged() {
    assert_eq!(
        value_of("data B = Off | On; f Off = 1.0; f On = 2.0;", "f On"),
        "Double(2.0)"
    );
}

#[test]
fn a_record_projection_still_reads_each_field() {
    assert_eq!(
        value_of(
            "data P = P { a :: Double, b :: Double };",
            "(P { a = 1.0, b = 2.0 }).b"
        ),
        "Double(2.0)"
    );
}

/// Compile `decls` plus a `main` that uses `body`, and return the IR so the
/// test can count what the arm actually emitted.
fn ir_of(decls: &str) -> crate::ir::Ir {
    let src = format!("{decls}\nmain = do {{ write (Just (show f)) stdout; return () }};");
    crate::compile(&src, Mode::Complete).unwrap_or_else(|e| panic!("must compile: {e}"))
}

/// How many `ValueProject` instructions a fragment holds.
fn projections(f: &crate::ir::FragmentIr) -> usize {
    f.blocks_ref()
        .iter()
        .flat_map(|b| b.instrs.iter())
        .filter(|i| {
            matches!(
                i,
                crate::ir::Stmt::Let {
                    rhs: crate::ir::Rhs::Prim {
                        op: crate::ir::Op::Project(_),
                        ..
                    },
                    ..
                }
            )
        })
        .count()
}

/// Compile a program with an explicit `Double` result, so the polymorphic
/// `show` never appears (it is a separate, known defect).
fn ir_of_double(decls: &str, expr: &str) -> crate::ir::Ir {
    let src = format!(
        "{decls}\nmain = do {{ write (Just (show (({expr}) :: Double))) stdout; return () }};"
    );
    crate::compile(&src, Mode::Complete).unwrap_or_else(|e| panic!("must compile: {e}"))
}

/// The `ValueProject` count in `main`'s own track.
///
/// MEASURED: `f` is INLINED into `main`, so the declaration that carries the
/// pattern is `main` — the helper's own declaration has no track. Reading
/// `fragments[0]` would read a PRELUDE body instead, which is why this goes
/// through `decls` by name.
fn main_projections(ir: &crate::ir::Ir) -> usize {
    let main = ir
        .decls
        .iter()
        .find(|d| d.name == "main")
        .and_then(|d| d.fragment.as_ref())
        .expect("`main` must have a track");
    // Under lazy constructor arguments the expression `f (...)` handed to
    // `show`/`Just` is suspended as a thunk fragment, so the arm's projections
    // may live in a fragment reachable from `main` rather than in `main`'s own
    // track. Count every fragment reachable through closure edges, and subtract
    // the PRELUDE/library projection cost measured by a program that never
    // mentions `f` (the `show`/`write` path itself has its own projections).
    fn reachable(ir: &crate::ir::Ir) -> usize {
        let main = ir
            .decls
            .iter()
            .find(|d| d.name == "main")
            .and_then(|d| d.fragment.as_ref())
            .expect("`main` must have a track");
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut total = projections(main);
        for b in main.blocks_ref() {
            for i in &b.instrs {
                if let crate::ir::Stmt::Let {
                    rhs: crate::ir::Rhs::Closure { fragment, .. },
                    ..
                } = i
                {
                    stack.push(*fragment as usize);
                }
            }
        }
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(f) = ir.fragments.get(id) else {
                continue;
            };
            total += projections(f);
            for b in f.blocks_ref() {
                for i in &b.instrs {
                    if let crate::ir::Stmt::Let {
                        rhs: crate::ir::Rhs::Closure { fragment, .. },
                        ..
                    } = i
                    {
                        stack.push(*fragment as usize);
                    }
                }
            }
        }
        total
    }
    let baseline = ir_of_double("", "1.0");
    reachable(ir) - reachable(&baseline)
}

#[test]
fn binding_a_pattern_variable_does_not_extract_every_field() {
    // MEASURED on GHC 9.10.3: `f p = case p of P x y -> x` compiles to
    // `case p of { P x [Occ=Once1] _ [Occ=Dead] -> x }` — the UNUSED field is
    // marked dead and never loaded. rill used to extract BOTH fields into
    // registers (`ValueMatch` allocated one per constructor arity), so the
    // wildcard bought nothing.
    //
    // The assertion is on the IR, not on timing: the arm's body reads ONE
    // field, so exactly one `ValueProject` reaches the fragment.
    // The control: both fields read.
    let ir = ir_of_double(
        "data P = P { a :: Double, b :: Double };\n\
         f p = case p of { P x y -> x + y };",
        "f (P 1.0 2.0)",
    );
    let both = main_projections(&ir);
    assert_eq!(
        both, 2,
        "the arm reads BOTH fields, so exactly two projections (got {both})"
    );

    // Now the measured case: only ONE field is read.
    let ir = ir_of_double(
        "data P = P { a :: Double, b :: Double };\n\
         f p = case p of { P x y -> x };",
        "f (P 1.0 2.0)",
    );
    let one = main_projections(&ir);
    assert_eq!(
        one, 1,
        "only x is read, so exactly ONE projection — the unused field must not \
         be extracted (got {one})"
    );
}

#[test]
fn a_discarded_projection_is_still_written() {
    // An arm may bind a variable it never uses (`P _ y -> 9.0`). Because a
    // pattern variable is an alias, NO projection is emitted for it — but the
    // program must still RUN, with the arm's own result. A projection emitted
    // for a name nobody reads would either write a register nothing consumes
    // or, worse, project a field of a value the arm never had.
    //
    // MEASURED on GHC 9.10.3: `case P 1 2 of { P x y -> 9.0 }` answers `9.0`
    // with both binders `[Occ=Dead]`.
    assert_eq!(
        value_of(
            "data P = P { a :: Double, b :: Double };",
            "case (P { a = 1.0, b = 2.0 }) of { P x y -> 9.0 }"
        ),
        "Double(9.0)"
    );
    // Both names used: the discard must not have broken the live case either.
    assert_eq!(
        value_of(
            "data P = P { a :: Double, b :: Double };",
            "case (P { a = 1.0, b = 2.0 }) of { P x y -> x + y }"
        ),
        "Double(3.0)"
    );
    // The IR: nothing reads field 0 or 1, so no projection is emitted at all.
    let ir = ir_of_double(
        "data P = P { a :: Double, b :: Double };\n\
         f p = case p of { P x y -> 9.0 };",
        "f (P 1.0 2.0)",
    );
    assert_eq!(
        main_projections(&ir),
        0,
        "an arm that reads neither field must emit no projection"
    );
}
